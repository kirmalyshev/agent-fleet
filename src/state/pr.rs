//! Pull requests in the reducer: `pr.state` observations, the fold of each PR's lifecycle
//! (`apply_pr_lifecycle` over `crate::pr_lifecycle`), and the implementer, reviewer and verdict
//! checks.

use super::*;
use crate::state::task_project;

/// One `pr.state` observation: what the PR looked like, who read it and when.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PrObserved {
    pub state: crate::event::PrState,
    pub by: String,
    pub at: DateTime<Utc>,
}

/// How long a merge waits for a reviewer that is up and was asked at the READY's sha (#2830).
pub(crate) const REVIEW_WAIT: chrono::Duration = chrono::Duration::minutes(30);

/// Somebody asked to review a READY's sha who has not answered (`State::reviewing`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Reading {
    pub agent: String,
    /// When a merge stops waiting for it: past, it was not waited for any longer.
    pub until: DateTime<Utc>,
    /// It is not up yet: `until` is the end of its start, and once up it has `REVIEW_WAIT`.
    pub starting: bool,
}

/// Who already has the review of a READY's sha (`State::review_taken`), by name.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ReviewTaken {
    Reading(Vec<String>),
    Reviewed(Vec<String>),
}

/// What keeps a worker's READY from taking a PR over from its implementer.
#[derive(Debug, Clone, PartialEq)]
enum TakeoverGap {
    /// It owns no task the implementer had directly before it.
    NoTask,
    /// It took that task itself.
    NotGiven(String),
    /// It told READY before it was given that task.
    BeforeAssignment(String),
    Up,
    DownSince(DateTime<Utc>),
    /// The log never saw it up, so nothing shows that it ended.
    Unseen,
}

impl TakeoverGap {
    fn say(&self, old: &str, new: &str, at: DateTime<Utc>) -> String {
        const WHO: &str = "a lead, the coordinator or the operator";
        let add = |task: &str| format!("`agent-fleet task add {task} --to {new}`");
        match self {
            Self::NoTask => format!(
                "you own no task that {old} had directly before you; {WHO} gives it to you ({})",
                add("<task>")
            ),
            Self::NotGiven(task) => format!(
                "you took {task} yourself; you release it (`agent-fleet task rm {task} --release`) and {WHO} gives it to you ({})",
                add(task)
            ),
            Self::BeforeAssignment(task) => format!("a READY written after you were given {task}"),
            Self::Up => format!("{old} is not gone: it is up or starting"),
            Self::Unseen => format!("nothing in the log shows that {old} ended"),
            Self::DownSince(since) => format!(
                "{old} is down for {} min only, and counts as gone after {}",
                (at - *since).num_minutes().max(0),
                GONE_AFTER.num_minutes()
            ),
        }
    }
}

impl State {
    /// The agent that reported `READY` for `<repo>#<pr>`: its implementer — a plain worker,
    /// never a lead, a root or the PR's reviewer. The PR lifecycle binds the first candidate's
    /// READY and keeps it until `merge.done`; ordinary later tells cannot erase it.
    pub fn implementer_of(&self, repo: &str, pr: u64) -> Option<&str> {
        self.open_pr(repo, pr)?.implementer.as_deref()
    }

    /// The sha an open PR's reviewer still owes a REVIEW at, when `task` is that reviewer's
    /// task: its attempt is requested or running, and no `review.posted` moved it on (#460). A
    /// post kept pending until the spawn result lands counts as posted.
    pub fn review_task_unposted(&self, task: &str) -> Option<&str> {
        use crate::pr_lifecycle::{PrLifecycle, ReviewState, same_sha};
        self.prs.values().find_map(|p| match p {
            PrLifecycle::Open(open) => match &open.review {
                ReviewState::Requested {
                    sha,
                    task: t,
                    reviewer,
                    ..
                } if t == task
                    && !open
                        .review_posts
                        .iter()
                        .any(|p| &p.by == reviewer && same_sha(&p.sha, sha)) =>
                {
                    Some(sha.as_str())
                }
                ReviewState::Running { sha, task: t, .. } if t == task => Some(sha.as_str()),
                _ => None,
            },
            _ => None,
        })
    }

    /// A CHANGES, FIX or REVIEW told to `to`, by anybody: leads ask for changes under each. It
    /// stands against each open pull request `to` said READY on, until it says READY again
    /// (#3185). Which one was meant is not read, nor whether a REVIEW only said yes.
    pub(super) fn note_changes_told(&mut self, to: &str, kind: &str, at: DateTime<Utc>) {
        use crate::event::TellKind;
        if !matches!(
            TellKind::parse(kind),
            TellKind::Changes | TellKind::Fix | TellKind::Review
        ) {
            return;
        }
        for pr in self.prs.values_mut() {
            if let crate::pr_lifecycle::PrLifecycle::Open(open) = pr
                && let Some(ready) = open.ready.as_mut().filter(|r| r.worker == to)
            {
                ready.told = Some(crate::pr_lifecycle::ToldSince::Changes(at));
            }
        }
    }

    /// The open lifecycle of `<repo>#<pr>`, absent before its first lifecycle event and after
    /// `merge.done` ends it.
    pub fn open_pr(&self, repo: &str, pr: u64) -> Option<&crate::pr_lifecycle::OpenPr> {
        match self.prs.get(&Self::verdict_key(repo, pr)) {
            Some(crate::pr_lifecycle::PrLifecycle::Open(open)) => Some(open),
            _ => None,
        }
    }

    /// Who still reviews `<repo>#<pr>` at its newest READY (#2830): each agent asked at that sha
    /// that is up or starting and gave no review and no verdict there, nor at `head`, the commit
    /// about to be merged. One that is blocked, or whose state cannot be read, counts: it may hold
    /// a finding. The READY's sha, and nobody where the state is of a hub that keeps no `asked`.
    pub(crate) fn reviewing(
        &self,
        repo: &str,
        pr: u64,
        head: &str,
        now: DateTime<Utc>,
    ) -> Option<(String, Vec<Reading>)> {
        let open = self.open_pr(repo, pr)?;
        let sha = open.asked.first()?.sha.clone();
        let reading = open
            .asked
            .iter()
            .filter(|a| !a.answered(&[sha.as_str(), head]))
            .filter(|a| crate::pr_lifecycle::author(open, &a.agent).is_none())
            .filter_map(|a| self.reading(&a.agent, a.at, now))
            .collect();
        Some((sha, reading))
    }

    /// Who already has the review of `<repo>#<pr>` at its newest READY, and that sha: whoever
    /// reads it and is still waited for, else whoever reviewed it there. `None` where another
    /// reviewer is of use: no READY, nobody asked, or all of them gone or silent past their time.
    pub(crate) fn review_taken(
        &self,
        repo: &str,
        pr: u64,
        now: DateTime<Utc>,
    ) -> Option<(String, ReviewTaken)> {
        use crate::pr_lifecycle::{ReviewState, author, newest_ready, same_sha};
        let open = self.open_pr(repo, pr)?;
        let (sha, _) = newest_ready(open)?;
        let reading: Vec<String> = (self.reviewing(repo, pr, &sha, now).into_iter())
            .filter(|(at, _)| same_sha(at, &sha))
            .flat_map(|(_, reading)| reading)
            .filter(|r| r.until > now)
            .map(|r| r.agent)
            .collect();
        if !reading.is_empty() {
            return Some((sha, ReviewTaken::Reading(reading)));
        }
        let mut answered: Vec<String> = (open.asked.iter())
            .filter(|a| open.reviewed_by(&a.agent, &sha) && author(open, &a.agent).is_none())
            .map(|a| a.agent.clone())
            .collect();
        if let ReviewState::Reviewed { sha: at, by, .. } = &open.review
            && same_sha(at, &sha)
            && !answered.contains(by)
        {
            answered.push(by.clone());
        }
        (!answered.is_empty()).then_some((sha, ReviewTaken::Reviewed(answered)))
    }

    /// `agent`, asked at `asked`, as somebody a merge waits for; `None` when it is gone, was
    /// retired or never came.
    fn reading(&self, agent: &str, asked: DateTime<Utc>, now: DateTime<Utc>) -> Option<Reading> {
        use crate::presence::Life;
        use crate::state::{Coming, GONE_AFTER, SpawnPhase};
        let coming = self.coming(agent, now);
        let up = match self.life(agent, now) {
            Life::Up => true,
            // It was up and may be back.
            Life::Down { since } => {
                now - since < GONE_AFTER
                    && !matches!(coming, Coming::Starting | Coming::Failed)
                    && self.agents.last_session(agent).is_some()
            }
            Life::Retiring | Life::Retired | Life::Gone { .. } => return None,
            Life::Requested { .. } | Life::Unknown => false,
        };
        if up {
            let since = self.spawn_of(agent).map_or(asked, |sp| match &sp.phase {
                SpawnPhase::Up { answer } => answer.at,
                SpawnPhase::Running { start } => start.at,
                _ => sp.since,
            });
            return Some(Reading {
                agent: agent.to_string(),
                until: asked.max(since) + REVIEW_WAIT,
                starting: false,
            });
        }
        if coming != Coming::Starting {
            return None;
        }
        Some(Reading {
            agent: agent.to_string(),
            until: self.start_ends(agent)?,
            starting: true,
        })
    }

    /// Whether this `<repo>#<pr>` key's lifecycle ended, merged or closed. Terminal lifecycle
    /// state is the only done set: late verdicts or READYs cannot resurrect entries beside it.
    pub fn pr_ended(&self, key: &str) -> bool {
        matches!(
            self.prs.get(key),
            Some(crate::pr_lifecycle::PrLifecycle::Ended(_))
        )
    }

    /// Whether it ended by a merge.
    pub fn pr_merged(&self, key: &str) -> bool {
        matches!(
            self.prs.get(key),
            Some(crate::pr_lifecycle::PrLifecycle::Ended(e)) if !e.closed
        )
    }

    /// How `<repo>#<pr>` ended, once it did.
    pub(crate) fn ended_pr(&self, repo: &str, pr: u64) -> Option<&crate::pr_lifecycle::PrEnded> {
        match self.prs.get(&Self::verdict_key(repo, pr))? {
            crate::pr_lifecycle::PrLifecycle::Ended(end) => Some(end),
            crate::pr_lifecycle::PrLifecycle::Open(_) => None,
        }
    }

    /// Who is told what `by` said of a PR after its merge (#2830): the lead of its author and who
    /// asked for the merge, each once and never `by` itself. For one that is gone, the agent that
    /// took it over, else the first lead above that is up.
    pub(crate) fn hears_late(&self, end: &crate::pr_lifecycle::PrEnded, by: &str) -> Vec<String> {
        let lead = end.lead.clone().or_else(|| {
            let author = end.ready_by.as_deref()?;
            crate::state::lead_of_agent(self, author)
        });
        let mut out: Vec<String> = Vec::new();
        for who in [lead, end.merged_by.clone()].into_iter().flatten() {
            let now = self.hears_for(&who);
            if now != by && !out.iter().any(|a| a == now) {
                out.push(now.to_string());
            }
        }
        out
    }

    /// Who is told how a PR ended (#3051): whoever sent its last READY, else that one's lead. None
    /// is told of a merge it asked for itself, nor while nobody of them is up.
    pub(crate) fn hears_end<'a>(
        &'a self,
        end: &'a crate::pr_lifecycle::PrEnded,
    ) -> Option<&'a str> {
        let author = self.hears_for(end.ready_by.as_deref()?);
        let who = match (self.agents.contains_key(author), &end.lead) {
            (false, Some(lead)) => self.hears_for(lead),
            _ => author,
        };
        let asked = end.merged_by.as_deref().map(|by| (by, self.hears_for(by)));
        let own = asked.is_some_and(|(by, now)| who == by || who == now);
        (self.agents.contains_key(who) && !own).then_some(who)
    }

    /// Who hears what was for `who`: itself while it is up, else the agent that took it over, else
    /// the first lead above that is up.
    fn hears_for<'a>(&'a self, who: &'a str) -> &'a str {
        let up = |a: &str| self.agents.contains_key(a);
        let mut now = who;
        // A handoff chain ends; the bound is for a record that says otherwise.
        for _ in 0..16 {
            match self.superseded(now).filter(|_| !up(now)) {
                Some(next) => now = next,
                None => break,
            }
        }
        if up(now) {
            return now;
        }
        self.chain(now).into_iter().find(|a| up(a)).unwrap_or(now)
    }

    /// Who asked the fleet for the merge of `<repo>#<pr>`: the newest request that was not
    /// refused.
    fn merge_asker(&self, repo: &str, pr: u64) -> Option<String> {
        self.merges
            .values()
            .filter(|m| m.request.pr == pr && m.request.repo.eq_ignore_ascii_case(repo))
            .filter(|m| m.result.as_ref().is_none_or(|r| r.ok))
            .max_by_key(|m| m.since)
            .map(|m| m.by.clone())
            .filter(|by| crate::event::is_agent_id(by))
    }

    /// The canonical verdict state of `<repo>#<pr>`, while the PR lifecycle is open.
    pub fn verdict_of(&self, repo: &str, pr: u64) -> Option<&crate::pr_lifecycle::VerdictState> {
        Some(&self.open_pr(repo, pr)?.verdict)
    }

    /// The spawn's `why` and its task's title, lower case.
    fn spawn_text(&self, sp: &Spawn) -> String {
        let title = self
            .tasks
            .get(&crate::state::task_of(sp))
            .map(|t| t.title.as_str())
            .unwrap_or_default();
        format!("{}\n{}", sp.request.why, title).to_ascii_lowercase()
    }

    /// Whether an issue and a pull request of `repo` are numbered apart, as a host said: `#<n>`
    /// is then the issue, and the pull request is `#pr<n>` (#2141).
    pub fn numbers_apart(&self, repo: &str) -> bool {
        self.numbers_apart.contains(&repo.to_ascii_lowercase())
    }

    /// The pull request free text names (`reference`, then `text`).
    pub(crate) fn pr_in(&self, reference: &str, text: &str) -> Option<(String, u64)> {
        pr_where(reference, text, |repo| !self.numbers_apart(repo))
    }

    /// The repository and number a reference that is one pull request and nothing else names:
    /// `<repo>#pr<n>`, or `<repo>#<n>` where the two are not numbered apart.
    pub(crate) fn referred_pr<'a>(&self, reference: &'a str) -> Option<(&'a str, u64)> {
        let (repo, n) = reference.split_once('#')?;
        let n = match n.get(..2).filter(|p| p.eq_ignore_ascii_case("pr")) {
            Some(_) => &n[2..],
            None => (!self.numbers_apart(repo)).then_some(n)?,
        };
        let number: u64 = n.parse().ok()?;
        (n.bytes().all(|c| c.is_ascii_digit()) && !n.starts_with('0')).then_some((repo, number))
    }

    /// The reference [`State::referred_pr`] reads as the pull request `n` of `repo`.
    pub(crate) fn pr_reference(&self, repo: &str, n: u64) -> String {
        match self.numbers_apart(repo) {
            true => format!("{repo}#pr{n}"),
            false => format!("{repo}#{n}"),
        }
    }

    /// Whether `reference` is the pull request `<repo>#<pr>`.
    pub(crate) fn refers_to_pr(&self, reference: &str, repo: &str, pr: u64) -> bool {
        self.referred_pr(reference)
            .is_some_and(|(r, n)| n == pr && r.eq_ignore_ascii_case(repo))
    }

    /// Whether `sp` is a reviewer spawn for `<repo>#<pr>`: one a host made (`review::serve`),
    /// its text naming `<repo>#<pr>`; or one a lead or root (by level) asked for with the
    /// `reviewer` profile in the PR's repo and its host answered ok, its text naming `#<pr>`
    /// (#516). With `at`, whether that was already proved then: its ok answer is timestamped no
    /// later, and the lead or root that asked already held the role.
    fn reviews_pr(&self, sp: &Spawn, repo: &str, pr: u64, at: Option<DateTime<Utc>>) -> bool {
        let answered = |at| sp.answered().is_some_and(|answered| answered <= at);
        if !sp.result().is_some_and(|r| r.ok) || !at.is_none_or(answered) {
            return false;
        }
        let text = self.spawn_text(sp);
        if crate::state::made(sp) {
            return names_either(&text, &Self::verdict_key(repo, pr));
        }
        sp.request.profile == "reviewer"
            && sp.request.repo.eq_ignore_ascii_case(repo)
            && at.map_or_else(
                || self.lead_or_root(&sp.by),
                |at| self.lead_or_root_before(&sp.by, at),
            )
            && (names_pr(&text, &format!("#pr{pr}"))
                || !self.numbers_apart(repo) && names_pr(&text, &format!("#{pr}")))
    }

    /// #2830: whether `sp` is a reviewer's spawn by the record: a host's (`made`), or one with
    /// no issue that a lead or root asked for with the `reviewer` profile and that came up (a
    /// `--reviews` one). What a retire may believe of its tree follows from this alone.
    pub(crate) fn reviewer_record(&self, sp: &Spawn) -> bool {
        self.asked_to_review(sp) && (crate::state::made(sp) || sp.result().is_some_and(|r| r.ok))
    }

    /// Whether `sp` asked for a reviewer, whatever became of it.
    fn asked_to_review(&self, sp: &Spawn) -> bool {
        crate::state::made(sp)
            || sp.request.profile == "reviewer"
                && sp.request.issue.is_none()
                && self.lead_or_root(&sp.by)
    }

    /// #2839: whether `id`, named `<repo>#<pr>`'s reviewer, was started as a reviewer and owns
    /// no task but that spawn's: its READY is then no claim of work. Without all of it, as for an
    /// adopted agent or one that also implements, the READY stands as it did.
    fn named_review_only(&self, repo: &str, pr: u64, id: &str) -> bool {
        self.open_pr(repo, pr)
            .and_then(|o| o.named_reviewer.as_ref())
            .is_some_and(|n| n.reviewer == id)
            && crate::state::find_spawn(self, id).is_some_and(|sp| {
                let own = crate::state::task_of(sp);
                self.asked_to_review(sp)
                    && (self.tasks.iter())
                        .all(|(task, t)| *task == own || t.owner_or_finisher() != Some(id))
            })
    }

    /// The newest reviewer spawn for `<repo>#<pr>` that made `agent` (`reviews_pr`).
    pub fn reviewer_of(&self, repo: &str, pr: u64, agent: &str) -> Option<&Spawn> {
        self.spawns
            .values()
            .filter(|sp| sp.request.agent == agent && self.reviews_pr(sp, repo, pr, None))
            .max_by_key(|sp| sp.since)
    }

    /// #2882: the pull requests the records say `agent` reviewed, and those reviewed at `sha`:
    /// by a host's spawn of a reviewer, a posted review, or a naming. Which repository to ask
    /// about a commit, never a proof of it.
    pub(crate) fn reviewed_prs(&self, agent: Option<&str>, sha: &str) -> Vec<(String, u64)> {
        use crate::pr_lifecycle::{PrLifecycle, same_sha};
        let theirs = |id: &str| agent == Some(id);
        let mut out = std::collections::BTreeSet::new();
        for sp in self.spawns.values().filter(|sp| crate::state::made(sp)) {
            if let Some((_, slug, pr, at)) = crate::state::made_parts(&sp.request.why)
                && (theirs(&sp.request.agent) || same_sha(&at, sha))
            {
                out.insert((slug.to_ascii_lowercase(), pr));
            }
        }
        for (key, pr) in &self.prs {
            let (posts, named) = match pr {
                PrLifecycle::Open(o) => (&o.recorded_reviews, o.named_reviewer.as_ref()),
                PrLifecycle::Ended(e) => (&e.recorded_reviews, None),
            };
            if (posts.iter().any(|p| theirs(&p.by) || same_sha(&p.sha, sha))
                || named.is_some_and(|n| theirs(&n.reviewer)))
                && let Some((slug, n)) = key.rsplit_once('#')
                && let Ok(n) = n.parse()
            {
                out.insert((slug.to_string(), n));
            }
        }
        out.into_iter().collect()
    }

    /// Whether the fold takes this observation: not a late older one, nor a move GitHub never
    /// makes.
    pub fn takes_pr_state(&self, d: &crate::event::PrState, at: DateTime<Utc>) -> bool {
        (self.pr_states.get(&Self::verdict_key(&d.repo, d.pr)))
            .is_none_or(|o| o.at <= at && o.state.state.may_become(d.state))
    }

    /// The `<repo>#<pr>` key `verdicts` keeps a verdict under: repo slugs are
    /// case-insensitive, so one written as `O/R#7` is the one `o/r#7` reads.
    pub fn verdict_key(repo: &str, pr: u64) -> String {
        format!("{}#{pr}", repo.to_ascii_lowercase())
    }

    /// The newest reviewer spawn for `<repo>#<pr>` at `sha` already proved at `at`.
    fn reviewer_spawn_before(
        &self,
        repo: &str,
        pr: u64,
        sha: &str,
        at: DateTime<Utc>,
    ) -> Option<&Spawn> {
        let sha8 = &sha[..8.min(sha.len())].to_ascii_lowercase();
        self.spawns
            .values()
            .filter(|sp| {
                self.reviews_pr(sp, repo, pr, Some(at))
                    && self.spawn_text(sp).contains(sha8.as_str())
            })
            .max_by_key(|sp| sp.since)
    }

    /// Whether a spawn that made `agent` a reviewer of `<repo>#<pr>` was already proved ok at
    /// `at`, at whatever sha it was spawned for. The standing reviewer handed a new sha
    /// (`review.handoff`, #454) is proved by its earlier spawn, whose text names the old sha;
    /// the lifecycle reaches `Running` or `Reviewed` at the new sha for it only through that
    /// host handoff, and it names `agent` alone, so no other agent is proved by it.
    fn made_reviewer_before(&self, repo: &str, pr: u64, agent: &str, at: DateTime<Utc>) -> bool {
        self.spawns
            .values()
            .any(|sp| sp.request.agent == agent && self.reviews_pr(sp, repo, pr, Some(at)))
    }

    /// What is missing from the proof that `writer`'s host-made reviewer spawn for
    /// `<repo>#<pr>` at `sha` was ok by `at`, or `None` when it is all there (#1129).
    fn reviewer_spawn_gap(
        &self,
        repo: &str,
        pr: u64,
        sha: &str,
        writer: &str,
        at: DateTime<Utc>,
    ) -> Option<String> {
        let sha8 = sha[..8.min(sha.len())].to_ascii_lowercase();
        let sp = self.spawns.values().find(|sp| {
            let text = self.spawn_text(sp);
            sp.request.agent == writer
                && made(sp)
                && names_either(&text, &Self::verdict_key(repo, pr))
                && text.contains(&sha8)
        })?;
        match (sp.result(), sp.answered()) {
            (Some(r), Some(answered)) if r.ok && answered > at => Some(format!(
                "the spawn of {writer} answered ok after this verdict was written"
            )),
            (Some(r), _) if r.ok => None,
            _ => Some(format!("the spawn of {writer} has no ok result yet")),
        }
    }

    /// The profile, repository and lead evidence a worker's spawn and role currently prove for
    /// its durable READY. The lifecycle keeps them because the spawn record prunes first.
    fn ready_context(&self, worker: &str) -> (Option<String>, Option<String>, Option<String>) {
        let spawn = crate::state::find_spawn(self, worker);
        (
            self.profile_of(worker).map(str::to_string),
            spawn.map(|sp| sp.request.repo.clone()),
            self.roles
                .get(worker)
                .and_then(|r| r.lead.clone())
                .or_else(|| spawn.and_then(|sp| sp.request.lead.clone()))
                .or_else(|| spawn.map(|sp| sp.by.clone())),
        )
    }

    /// Whether `id` may bind as `<repo>#<pr>`'s implementer: a plain worker — no lead or
    /// root role, and not the PR's reviewer (`reviews_pr`).
    fn implementer_candidate(&self, repo: &str, pr: u64, id: &str) -> bool {
        let lifecycle_reviewer = self.open_pr(repo, pr).is_some_and(|open| {
            use crate::pr_lifecycle::ReviewState;
            match &open.review {
                ReviewState::Requested { reviewer, .. } | ReviewState::Running { reviewer, .. } => {
                    reviewer == id
                }
                _ => false,
            }
        });
        !self.lead_or_root(id)
            && !lifecycle_reviewer
            && self.reviewer_of(repo, pr, id).is_none()
            && !self.named_review_only(repo, pr, id)
    }

    /// Whether `id`'s READY on `<repo>#<pr>` can only mean that it did the work: it may bind as
    /// the implementer, and nobody named it the reviewer.
    fn tells_own_ready(&self, repo: &str, pr: u64, id: &str) -> bool {
        self.implementer_candidate(repo, pr, id)
            && !self.open_pr(repo, pr).is_some_and(|open| {
                let named = open.named_reviewer.as_ref();
                named.is_some_and(|n| n.reviewer == id)
            })
    }

    /// #2252: the worker whose READY on `<repo>#<pr>` at `sha` it is, when `teller`, a lead or
    /// the root, would tell it in that worker's place and so become the PR's author: no
    /// implementer is bound, exactly one agent up below the teller has a tree that `seen` reported
    /// at `sha`, and the teller's own tree never was. Else `None`.
    pub fn ready_owner(
        &self,
        repo: &str,
        pr: u64,
        teller: &str,
        sha: &str,
        seen: &[crate::event::WorktreeState],
    ) -> Option<&str> {
        if !self.lead_or_root(teller) || self.implementer_of(repo, pr).is_some() {
            return None;
        }
        let had = |id: &str| {
            let (Some(tree), Some(agent)) = (self.tree_path(id), self.agents.get(id)) else {
                return false;
            };
            seen.iter().any(|w| {
                w.host == agent.host
                    && w.path == tree
                    && crate::pr_lifecycle::same_sha(&w.head, sha)
            })
        };
        if had(teller) {
            return None;
        }
        let mut below = self.agents.keys().filter(|id| {
            self.chain(id).contains(&teller) && self.tells_own_ready(repo, pr, id) && had(id)
        });
        let one = below.next()?;
        below.next().is_none().then_some(one.as_str())
    }

    /// The move of `key` to a worker whose READY took it over, when there is one.
    fn takeover(&self, key: &str, now: DateTime<Utc>) -> Option<crate::pr_lifecycle::PrEvent> {
        let (repo, pr) = key.rsplit_once('#')?;
        let pr = pr.parse().ok()?;
        let open = self.open_pr(repo, pr)?;
        let old = open.implementer.as_deref()?;
        let evidence = open
            .ready_evidence
            .iter()
            .filter(|e| {
                e.worker != old
                    && e.sha.is_some()
                    && e.implementer_candidate
                    && !open.implementer_predecessors.contains(&e.worker)
            })
            .filter(|e| {
                self.task_gap(old, &e.worker, e.at).is_none()
                    && self.still_here(open, old, e.at, now).is_none()
                    && self.tells_own_ready(repo, pr, &e.worker)
            })
            .max_by_key(|e| e.at)?;
        let (profile, slug, lead) = self.ready_context(&evidence.worker);
        Some(crate::pr_lifecycle::PrEvent::ImplementerReplaced {
            old: old.to_string(),
            new: evidence.worker.clone(),
            profile,
            repo: slug,
            lead,
            gone: self.gone_reviewers(repo, pr),
        })
    }

    /// What is missing for a READY `new` wrote at `at` to carry on `old`'s work: it must have been
    /// given a task `old` had directly before. Every time is an event's, here and in
    /// `still_here`, so each replica answers the same.
    fn task_gap(&self, old: &str, new: &str, at: DateTime<Utc>) -> Option<TakeoverGap> {
        let mut nearest = Some(TakeoverGap::NoTask);
        for (id, t) in &self.tasks {
            let Some(before) = t.before.as_ref().filter(|b| b.agent == old) else {
                continue;
            };
            if t.owner() != Some(new) {
                continue;
            }
            if !before.given {
                if nearest == Some(TakeoverGap::NoTask) {
                    nearest = Some(TakeoverGap::NotGiven(id.clone()));
                }
            } else if t.assigned_at().is_none_or(|given| at < given) {
                nearest = Some(TakeoverGap::BeforeAssignment(id.clone()));
            } else {
                return None;
            }
        }
        nearest
    }

    /// Why `old` does not count as gone at `at`: retired by then, or down for `GONE_AFTER`. `now`
    /// is the time of the newest event. The down itself is read, not `life`'s end: that one may
    /// be counted from the spawn once the log forgot the down.
    fn still_here(
        &self,
        open: &crate::pr_lifecycle::OpenPr,
        old: &str,
        at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Option<TakeoverGap> {
        use crate::presence::Life;
        let life = self.life(old, now);
        if let Life::Up | Life::Retiring | Life::Requested { .. } = life {
            return Some(TakeoverGap::Up);
        }
        let away = self.agents.away_since(old);
        if life == Life::Retired
            && away.is_none_or(|since| since <= at)
            && self
                .retires
                .values()
                .any(|r| r.request.agent == old && r.removed() && r.since <= at)
        {
            return None;
        }
        // Started again after its READY, and not up yet.
        let told = open.ready.as_ref().map(|r| r.at);
        if life == Life::Unknown
            && crate::state::find_spawn(self, old)
                .is_some_and(|sp| told.is_none_or(|told| sp.since > told))
        {
            return Some(TakeoverGap::Up);
        }
        match away {
            Some(since) => (at - since < GONE_AFTER).then_some(TakeoverGap::DownSince(since)),
            // It was up once and its down is forgotten, so it went over `AWAY_KEPT` ago. That
            // says something of a READY of today only, not of an older one kept as evidence.
            None => (!self.up_in.contains_key(old)
                || now - at > crate::presence::AWAY_KEPT - GONE_AFTER)
                .then_some(TakeoverGap::Unseen),
        }
    }

    /// What to tell `sender`, whose READY on `<repo>#<pr>` at `at` will not move it (#1586):
    /// which proof is missing, and what brings it. `None` when it counts, and for whoever only
    /// passes a READY on or reviews: a lead, the root, the PR's reviewer.
    pub fn ready_note(
        &self,
        repo: &str,
        pr: u64,
        sender: &str,
        at: DateTime<Utc>,
    ) -> Option<String> {
        let open = self.open_pr(repo, pr)?;
        if self.named_review_only(repo, pr, sender) {
            let key = Self::verdict_key(repo, pr);
            return Some(format!(
                "you are {key}'s named reviewer: your READY claims no work on it, and a verdict is `agent-fleet verdict {key} READY|CHANGES <full head sha>`"
            ));
        }
        let old = open.implementer.as_deref().filter(|old| *old != sender)?;
        if self.lead_or_root(sender) || !self.tells_own_ready(repo, pr, sender) {
            return None;
        }
        // Its handoff may still fold, and then its READY counts.
        let handed = crate::state::find_spawn(self, sender)
            .is_some_and(|sp| sp.request.replaces.as_deref() == Some(old));
        if handed {
            return None;
        }
        let key = Self::verdict_key(repo, pr);
        let head =
            format!("the READY went out, but it does not move {key}: its implementer is {old}");
        if open.implementer_predecessors.iter().any(|p| p == sender) {
            return Some(format!("{head}, which took the PR over from you"));
        }
        let gaps: Vec<String> = [
            self.task_gap(old, sender, at),
            self.still_here(open, old, at, at),
        ]
        .iter()
        .flatten()
        .map(|gap| gap.say(old, sender, at))
        .collect();
        if gaps.is_empty() {
            return None;
        }
        Some(format!(
            "{head}. For you to take it over, this is missing: {}. Then tell READY again",
            gaps.join("; ")
        ))
    }

    /// The lifecycle's exact reviewer fact at `sha`, for a refusal: the reviewer it names,
    /// the sha it is really reviewing, or that no reviewer exists there. fleet.toml is host
    /// configuration, not hub evidence, so the missing-`review` case is the CLI's to explain.
    fn verdict_lifecycle_cause(
        &self,
        d: &crate::event::ReviewVerdict,
        at: DateTime<Utc>,
    ) -> String {
        use crate::pr_lifecycle::same_sha;
        use crate::pr_lifecycle::short_sha;
        let open = self.open_pr(&d.repo, d.pr);
        if let Some(open) = open
            && let Some(reviewer) = open.review.reviewer_named_at(&d.sha)
        {
            // Naming is not proof: say which half is missing (#1129).
            return match self.reviewer_spawn_gap(&d.repo, d.pr, &d.sha, reviewer, at) {
                Some(gap) => gap,
                None => format!("the lifecycle names {reviewer} as reviewer at this sha"),
            };
        }
        // A lead or root's hand spawn with the reviewer profile counts as review evidence even
        // though the host-spawned review lifecycle does not own it (#516). Name it by the same
        // sha proof the acceptance rule uses.
        if let Some(spawn) = self.reviewer_spawn_before(&d.repo, d.pr, &d.sha, at) {
            return format!(
                "the lifecycle names {} as reviewer at this sha",
                spawn.request.agent
            );
        }
        let sha_moved = open.and_then(|open| {
            open.review
                .sha()
                .or(open.ready.as_ref().map(|ready| ready.sha.as_str()))
        });
        if let Some(current) = sha_moved.filter(|at| !same_sha(at, &d.sha)) {
            let reviewer_exists = open.is_some_and(|open| open.review.has_reviewer())
                || self
                    .reviewer_spawn_before(&d.repo, d.pr, current, at)
                    .is_some();
            if reviewer_exists {
                return format!(
                    "the sha moved: the lifecycle reviews {}, not {}",
                    short_sha(current),
                    short_sha(&d.sha)
                );
            }
        }
        "the lifecycle names no reviewer at this sha".into()
    }

    /// Whether `writer`'s READY may lift a CHANGES at the same sha written by someone else:
    /// the root, an agent made as a reviewer of this PR, or the one named its reviewer (#1268). A
    /// lead or another agent may not.
    fn lifts_veto(&self, writer: &str, repo: &str, pr: u64, at: DateTime<Utc>) -> bool {
        self.is_root(writer)
            || self.made_reviewer_before(repo, pr, writer, at)
            || self.named_reviewer_before(repo, pr, writer, at)
    }

    /// Whether a CHANGES by `by` is a hold on `open` (#1377): the root's, or one by a lead of
    /// its task — the lead its READY recorded, or one above its implementer or author.
    pub fn holds(&self, open: &crate::pr_lifecycle::OpenPr, by: &str) -> bool {
        self.is_root(by)
            || open.ready.as_ref().and_then(|r| r.lead.as_deref()) == Some(by)
            || open
                .implementer
                .iter()
                .chain(&open.lead_authors)
                .any(|author| self.chain(author).contains(&by))
    }

    /// What lifts `by`'s open CHANGES on `open` (the PR `key`), in words that name only what the
    /// fold accepts: a writer who is gone gives no verdict any more (#2830).
    pub fn how_lifted(&self, open: &crate::pr_lifecycle::OpenPr, by: &str, key: &str) -> String {
        let ready = format!("runs `agent-fleet verdict {key} READY <sha>`");
        let up = self.agents.contains_key(by) || self.is_root(by);
        match (self.holds(open, by), up) {
            (false, true) => format!("answer it, then {by} {ready}"),
            (false, false) => format!(
                "{by} is gone: start a new reviewer with `agent-fleet spawn <owner/repo> --reviews {key}`, or push a new head"
            ),
            (true, true) => {
                format!("answer it, then {by} or the root {ready}; nobody else lifts it")
            }
            (true, false) => {
                format!("{by} is gone: the root {ready}, or push a new head; nobody else lifts it")
            }
        }
    }

    /// The writers of `<repo>#<pr>`'s open CHANGES that are holds (`holds`) against `writer`:
    /// a hold is lifted only by its own writer or the root (#1377).
    fn held_against(&self, repo: &str, pr: u64, writer: &str) -> Vec<String> {
        let Some(open) = self.open_pr(repo, pr) else {
            return Vec::new();
        };
        open.open_changes()
            .into_iter()
            .map(|(by, _)| by)
            .filter(|by| *by != writer && !self.is_root(writer) && self.holds(open, by))
            .map(str::to_string)
            .collect()
    }

    /// The writers of `<repo>#<pr>`'s posted reviews that are not up (#1386).
    fn gone_reviewers(&self, repo: &str, pr: u64) -> Vec<String> {
        use crate::pr_lifecycle::ReviewState;
        let Some(open) = self.open_pr(repo, pr) else {
            return Vec::new();
        };
        let current = match &open.review {
            ReviewState::Reviewed { by, .. } => Some(by),
            _ => None,
        };
        open.recorded_reviews
            .iter()
            .map(|post| &post.by)
            .chain(current)
            .filter(|by| !self.agents.contains_key(by))
            .cloned()
            .collect()
    }

    /// Whether `agent` is the PR's named reviewer (#1265), at any head after its naming, and still
    /// independent of the PR's author.
    fn named_reviewer_before(&self, repo: &str, pr: u64, agent: &str, at: DateTime<Utc>) -> bool {
        self.open_pr(repo, pr).is_some_and(|open| {
            open.named_reviewer
                .as_ref()
                .is_some_and(|n| n.reviewer == agent && n.at <= at)
                && crate::pr_lifecycle::naming_refused(open, agent, "").is_none()
        })
    }

    /// Why a `review.verdict` written by `writer` does not count for `<repo>#<pr>` at `sha`:
    /// the writer is the PR's own implementer, or neither the reviewer spawned for
    /// it at this sha nor a lead or root (the implementer's chain, or a domain-lead or
    /// root-coordinator anywhere). `None` when it counts. A `CHANGES` is a veto — anyone's
    /// counts — so a refused writer can never lose the right to stop a merge.
    pub(crate) fn verdict_refused(
        &self,
        writer: &str,
        d: &crate::event::ReviewVerdict,
        at: DateTime<Utc>,
    ) -> Option<String> {
        if d.verdict == crate::event::Verdict::Changes {
            return None;
        }
        use crate::pr_lifecycle::Author;
        let open = self.open_pr(&d.repo, d.pr);
        // An author is refused before rank or a reviewer spawn counts: a lead who took the work
        // over is not independent of it, and a spawn that names the implementer its own reviewer
        // is a degenerate self-review.
        match open.and_then(|o| crate::pr_lifecycle::author(o, writer)) {
            Some(Author::Implementer) => {
                return Some(format!(
                    "{writer} is {}#{}'s implementer; the lead or the root may give the verdict",
                    d.repo, d.pr
                ));
            }
            Some(Author::Lead) => {
                let key = format!("{}#{}", d.repo, d.pr);
                return Some(crate::pr_lifecycle::lead_author_refusal(&key, writer));
            }
            Some(Author::Ready) | None => {}
        }
        let implementer = self.implementer_of(&d.repo, d.pr);
        // With no author known at all, rank proves no independence either (#1265): only the PR's
        // reviewer, spawned or named, counts.
        let author_known =
            implementer.is_some() || open.is_some_and(|o| !o.lead_authors.is_empty());
        if author_known && self.lead_or_root_before(writer, at) {
            return None;
        }
        if self.named_reviewer_before(&d.repo, d.pr, writer, at) {
            return None;
        }
        let spawn_proved_at_verdict = self
            .reviewer_spawn_before(&d.repo, d.pr, &d.sha, at)
            .is_some();
        let lifecycle_reviewer = self.open_pr(&d.repo, d.pr).is_some_and(|open| {
            use crate::pr_lifecycle::{ReviewState, same_sha};
            match &open.review {
                ReviewState::Running {
                    sha,
                    reviewer,
                    since,
                    ..
                } => {
                    reviewer == writer
                        && same_sha(sha, &d.sha)
                        && *since <= at
                        && (spawn_proved_at_verdict
                            || self.made_reviewer_before(&d.repo, d.pr, writer, at))
                }
                ReviewState::Reviewed {
                    sha,
                    by: reviewer,
                    at: posted,
                    ..
                } => {
                    reviewer == writer
                        && same_sha(sha, &d.sha)
                        && *posted <= at
                        && (self
                            .reviewer_spawn_before(&d.repo, d.pr, &d.sha, *posted)
                            .is_some()
                            || self.made_reviewer_before(&d.repo, d.pr, writer, *posted))
                }
                _ => false,
            }
        });
        if lifecycle_reviewer
            || self
                .reviewer_spawn_before(&d.repo, d.pr, &d.sha, at)
                .is_some_and(|sp| sp.request.agent == writer)
            || implementer.is_some_and(|i| self.chain_before(i, at).contains(&writer))
        {
            return None;
        }
        if !author_known && self.lead_or_root_before(writer, at) {
            let (repo, pr) = (&d.repo, d.pr);
            return Some(format!(
                "{repo}#{pr} has no known author: nobody sent a READY tell on it, so the verdict of {writer}, a lead or the root, does not count by rank. Start its reviewer with `agent-fleet spawn {repo} --reviews {repo}#{pr}`; or a lead or the root names another agent that did not write it with `agent-fleet reviewer {repo}#{pr} <agent>`; or its author tells READY"
            ));
        }
        Some(format!(
            "{writer} is no reviewer, lead or root for {}#{} at {}: {}; the lead or the root may give the verdict{}",
            d.repo,
            d.pr,
            crate::pr_lifecycle::short_sha(&d.sha),
            self.verdict_lifecycle_cause(d, at),
            crate::pr_lifecycle::naming_hint(
                self.open_pr(&d.repo, d.pr),
                &d.repo,
                d.pr,
                &d.sha,
                writer
            )
        ))
    }

    /// What the fold already holds about reviewer spawn `sp`'s agent and task: its down, its
    /// closed task, its accepted retire. Each was a one-shot lifecycle event when it folded, so a
    /// spawn replayed later (its READY folded late) gets them again through the same table.
    fn reviewer_fold_evidence(&self, sp: &Spawn) -> Vec<crate::pr_lifecycle::PrEvent> {
        use crate::pr_lifecycle::PrEvent;
        // The lifecycle names the agent the answer names (#883), so its evidence keys on it.
        let agent = sp
            .result()
            .filter(|r| r.ok && crate::event::is_agent_id(&r.agent))
            .map_or(&sp.request.agent, |r| &r.agent);
        let mut out = Vec::new();
        if let Some(at) = self.agents.away_since(agent) {
            out.push(PrEvent::ReviewerDown {
                agent: agent.clone(),
                at,
            });
        }
        let task = crate::state::task_of(sp);
        if let Some(t) = self.tasks.get(&task)
            && t.state().is_terminal()
        {
            out.push(PrEvent::ReviewerTaskClosed { task, at: t.since });
        }
        // Only a retire asked since this spawn: an older one retired an earlier life.
        if let Some(r) = self
            .retires
            .values()
            .find(|r| r.removed() && &r.request.agent == agent && r.since >= sp.since)
        {
            out.push(PrEvent::ReviewerRetired {
                agent: agent.clone(),
                at: r.since,
            });
        }
        out
    }

    /// The keys of the PRs whose lifecycle is open.
    fn open_pr_keys(&self) -> Vec<String> {
        self.prs
            .iter()
            .filter(|(_, p)| matches!(p, crate::pr_lifecycle::PrLifecycle::Open(_)))
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// Fold one event into the canonical PR lifecycle. The mapping from protocol events to
    /// lifecycle inputs lives here; every state move itself is `pr_lifecycle::next`'s table.
    pub(super) fn apply_pr_lifecycle(&mut self, e: &Event, k: &Known, agent_down_counted: bool) {
        use crate::pr_lifecycle::PrEvent;
        let ts = e.ts;
        let mut one: Vec<(String, PrEvent)> = Vec::new();
        let mut all: Vec<PrEvent> = Vec::new();
        match k {
            Known::MsgSent(d)
                if e.actor.kind == ActorKind::Agent && d.kind.eq_ignore_ascii_case("READY") =>
            {
                if let Some((slug, pr)) = self.pr_in(&d.reference, &d.text) {
                    // #1611: a task in place of the repository is the writer's own repository. A
                    // record under the task's name could never be found on GitHub, nor closed.
                    let own = self.ready_context(&e.actor.id).1;
                    let slug = own.filter(|own| names_a_task(&slug, own)).unwrap_or(slug);
                    let key = Self::verdict_key(&slug, pr);
                    // A replaced worker's READY may fold after its successful handoff. It is
                    // evidence for the replacement now accountable for the same work only when
                    // its own timestamp says the predecessor wrote it before that handoff
                    // answered; a later tell is the old attempt's evidence, not the new head.
                    let predecessor_handoff = self
                        .successful_replacement_spawn_of(&e.actor.id)
                        .and_then(Spawn::answered);
                    let worker = self
                        .prs
                        .get(&key)
                        .and_then(|lifecycle| match lifecycle {
                            crate::pr_lifecycle::PrLifecycle::Open(open)
                                if open
                                    .implementer_predecessors
                                    .iter()
                                    .any(|predecessor| predecessor == &e.actor.id)
                                    && predecessor_handoff
                                        .is_some_and(|answered| ts <= answered) =>
                            {
                                open.implementer.clone()
                            }
                            _ => None,
                        })
                        .unwrap_or_else(|| e.actor.id.clone());
                    let (profile, repo, lead) = self.ready_context(&worker);
                    // A READY that folds after the end was observed still meets it.
                    let observed = self.pr_states.get(&key).map(|o| PrEvent::Observed {
                        phase: o.state.state,
                        head: o.state.head.clone(),
                        by: self.merge_asker(&slug, pr),
                        at: o.at,
                    });
                    one.push((
                        key.clone(),
                        PrEvent::Ready {
                            worker: worker.clone(),
                            sha: crate::state::sha_of(&d.text),
                            implementer_candidate: self.implementer_candidate(&slug, pr, &worker),
                            profile,
                            repo,
                            lead,
                            at: ts,
                            gone: self.gone_reviewers(&slug, pr),
                        },
                    ));
                    // A lead or the root never binds as implementer; its tell makes it the author
                    // unless it was made this PR's reviewer (#1265).
                    if self.lead_or_root(&worker)
                        && !self.made_reviewer_before(&slug, pr, &worker, ts)
                    {
                        one.push((
                            key.clone(),
                            PrEvent::LeadAuthor {
                                agent: worker,
                                replaces: None,
                            },
                        ));
                    }
                    one.extend(observed.map(|o| (key, o)));
                }
            }
            // Only an observation the fold kept, and only of a PR that has a lifecycle.
            Known::PrState(d) => {
                let key = Self::verdict_key(&d.repo, d.pr);
                let kept = self
                    .pr_states
                    .get(&key)
                    .is_some_and(|o| o.at == ts && o.state == *d);
                if kept && self.prs.contains_key(&key) {
                    one.push((
                        key,
                        PrEvent::Observed {
                            phase: d.state,
                            head: d.head.clone(),
                            by: self.merge_asker(&d.repo, d.pr),
                            at: ts,
                        },
                    ));
                }
            }
            Known::MsgSent(d)
                if e.actor.kind == ActorKind::Agent
                    && d.kind.eq_ignore_ascii_case("BLOCKED")
                    && d.text.starts_with("HEAD is ")
                    && d.text.contains("not reviewed") =>
            {
                // The GENERIC brief's mismatch stop (#713): `HEAD is <x>, not <sha8>: not
                // reviewed` keyed at the PR. Whether the writer is the attempt's reviewer is
                // the lifecycle's judgment, not the reducer's.
                if let Some((slug, pr)) = self.pr_in(&d.reference, &d.text) {
                    let key = Self::verdict_key(&slug, pr);
                    one.push((
                        key,
                        PrEvent::ReviewerMismatch {
                            by: e.actor.id.clone(),
                            at: ts,
                        },
                    ));
                }
            }
            Known::SpawnRequested(d) => {
                if e.actor.id.starts_with("host:")
                    && let Some((worker, slug, pr, sha)) = crate::state::made_parts(&d.why)
                    && let Some(sp) = self.spawns.get(&e.id)
                    && crate::state::made(sp)
                {
                    let key = Self::verdict_key(&slug, pr);
                    one.push((
                        key.clone(),
                        PrEvent::ReviewerSpawn {
                            id: e.id.clone(),
                            worker,
                            sha,
                            task: crate::state::task_of(sp),
                            reviewer: d.agent.clone(),
                            at: ts,
                        },
                    ));
                    if let Some(result) = sp.result().cloned() {
                        one.push((
                            key.clone(),
                            PrEvent::ReviewerSpawnResult {
                                spawn: e.id.clone(),
                                ok: result.ok,
                                agent: result.agent,
                                error: result.error,
                                at: sp.answered().unwrap_or(ts),
                            },
                        ));
                    }
                    for ev in self.reviewer_fold_evidence(sp) {
                        one.push((key.clone(), ev));
                    }
                }
            }
            Known::SpawnResult(d) => {
                if let Some(re) = &e.re
                    && let Some(sp) = self.spawns.get(re)
                    && sp.result() == Some(d)
                    && crate::state::made(sp)
                    && let Some((worker, slug, pr, _sha)) =
                        crate::state::made_parts(&sp.request.why)
                {
                    let _ = worker;
                    one.push((
                        Self::verdict_key(&slug, pr),
                        PrEvent::ReviewerSpawnResult {
                            spawn: re.clone(),
                            ok: d.ok,
                            agent: d.agent.clone(),
                            error: d.error.clone(),
                            at: ts,
                        },
                    ));
                }
            }
            Known::ReviewPosted(d) => {
                one.push((
                    Self::verdict_key(&d.repo, d.pr),
                    PrEvent::ReviewPosted {
                        sha: d.sha.clone(),
                        findings: d.findings,
                        by: e.actor.id.clone(),
                        at: ts,
                    },
                ));
            }
            // Only a lead or the root names a reviewer (#1265).
            Known::ReviewerNamed(d) if self.lead_or_root_before(&e.actor.id, ts) => {
                one.push((
                    Self::verdict_key(&d.repo, d.pr),
                    PrEvent::ReviewerNamed {
                        reviewer: d.reviewer.clone(),
                        by: e.actor.id.clone(),
                        at: ts,
                    },
                ));
            }
            // Only a host hands a sha to the standing reviewer (the hub enforces it on the
            // wire too).
            Known::ReviewHandoff(d) if e.actor.id.starts_with("host:") => {
                one.push((
                    Self::verdict_key(&d.repo, d.pr),
                    PrEvent::ReviewerHandoff {
                        sha: d.sha.clone(),
                        reviewer: d.reviewer.clone(),
                        spawn: d.spawn.clone(),
                        task: d.task.clone(),
                        at: ts,
                    },
                ));
            }
            Known::ReviewVerdict(d) => {
                one.push((
                    Self::verdict_key(&d.repo, d.pr),
                    PrEvent::Verdict {
                        sha: d.sha.clone(),
                        verdict: d.verdict,
                        by: e.actor.id.clone(),
                        refused: self.verdict_refused(&e.actor.id, d, ts),
                        lifts_veto: self.lifts_veto(&e.actor.id, &d.repo, d.pr, ts),
                        held: self.held_against(&d.repo, d.pr, &e.actor.id),
                        at: ts,
                        at_head: d.at_head,
                    },
                ));
            }
            Known::MergeRequested(d) => {
                one.push((
                    Self::verdict_key(&d.repo, d.pr),
                    PrEvent::MergeRequested {
                        id: e.id.clone(),
                        sha: d.sha.clone(),
                        host: d.host.clone(),
                        by: e.actor.id.clone(),
                        at: ts,
                    },
                ));
            }
            Known::MergeResult(d) => {
                if let Some(re) = &e.re
                    && let Some(m) = self.merges.get(re)
                    && m.result.as_ref() == Some(d)
                {
                    one.push((
                        Self::verdict_key(&m.request.repo, m.request.pr),
                        PrEvent::MergeResult {
                            id: re.clone(),
                            ok: d.ok,
                            text: d.text.clone(),
                            at: ts,
                        },
                    ));
                }
            }
            Known::MergeDone(d) => {
                // The writer merged it on its own machine, or for a batch it started; a host did
                // it for who asked.
                let by = match crate::event::is_agent_id(&e.actor.id) {
                    true => Some(e.actor.id.clone()),
                    false => self.merge_asker(&d.repo, d.pr),
                };
                one.push((
                    Self::verdict_key(&d.repo, d.pr),
                    PrEvent::MergeDone {
                        sha: d.sha.clone(),
                        commit: d.commit.clone(),
                        skip_review: d.skip_review.clone(),
                        by,
                        at: ts,
                    },
                ));
            }
            Known::TaskAssigned(d) => {
                // A handoff's task move lands before its replacement is up (and the spawn may
                // still fail). Only an up assignee can take the review over; a down one's first
                // `agent.up` replays the assignment below.
                if let Some(task) = &e.task
                    && self.agents.contains_key(&d.agent)
                {
                    let replaces = self
                        .replaced_by(&d.agent, &e.actor.id)
                        .next()
                        .map(str::to_string);
                    all.push(PrEvent::ReviewerAssigned {
                        task: task.clone(),
                        agent: d.agent.clone(),
                        replaces,
                        at: ts,
                    });
                }
            }
            Known::TaskState(d) if d.state.is_terminal() => {
                if let Some(task) = &e.task {
                    all.push(PrEvent::ReviewerTaskClosed {
                        task: task.clone(),
                        at: ts,
                    });
                }
            }
            // The retire fold already judged the answer (#507): only a request that ended in a
            // removal of this agent, not superseded by a newer life, makes its reviewer gone.
            Known::RetireResult(d) => {
                let accepted =
                    e.re.as_ref()
                        .and_then(|re| self.retires.get(re))
                        .is_some_and(|r| r.removed() && r.request.agent == d.agent);
                if accepted {
                    all.push(PrEvent::ReviewerRetired {
                        agent: d.agent.clone(),
                        at: ts,
                    });
                }
            }
            Known::AgentDown(d) if agent_down_counted => {
                all.push(PrEvent::ReviewerDown {
                    agent: d.agent.clone(),
                    at: ts,
                });
            }
            // Not a refused up: the agent table holds, or last held, another session.
            Known::AgentUp(d) if self.agents.last_session(&d.agent) == Some(e.id.as_str()) => {
                all.push(PrEvent::ReviewerUp {
                    agent: d.agent.clone(),
                });
                for (task, t) in &self.tasks {
                    if t.owner() == Some(d.agent.as_str()) {
                        let replaces = self
                            .replaced_by(&d.agent, &e.actor.id)
                            .next()
                            .map(str::to_string);
                        all.push(PrEvent::ReviewerAssigned {
                            task: task.clone(),
                            agent: d.agent.clone(),
                            replaces,
                            at: ts,
                        });
                    }
                }
            }
            _ => {}
        }
        // None of these events moves an ended PR (`pr_lifecycle::next`), and most PRs are ended.
        for event in all {
            for key in self.open_pr_keys() {
                one.push((key, event.clone()));
            }
        }
        for (key, event) in one {
            let before = self.prs.get(&key).cloned().unwrap_or_default();
            let after = crate::pr_lifecycle::next(&key, &before, &event);
            if after != before {
                self.prs.insert(key, after);
            }
        }
        // READY can fold before the worker's spawn or role evidence that gives its durable
        // profile, repository and lead. When that evidence lands, re-offer the same READY at the
        // same timestamp through the table; equal-time evidence refreshes only what was missing.
        let ready_context_evidence = matches!(
            k,
            Known::SpawnRequested(_)
                | Known::SpawnResult(_)
                | Known::AgentUp(_)
                | Known::AgentRole(_)
        );
        if ready_context_evidence {
            for key in self.open_pr_keys() {
                let before = self.prs[&key].clone();
                let crate::pr_lifecycle::PrLifecycle::Open(open) = &before else {
                    continue;
                };
                let Some(worker) = open.implementer.clone() else {
                    continue;
                };
                let Some(evidence) = open
                    .ready_evidence
                    .iter()
                    .filter(|evidence| evidence.worker == worker)
                    .max_by_key(|evidence| evidence.at)
                    .cloned()
                else {
                    continue;
                };
                // Only a gap can be filled, and `ready_context` scans the spawns.
                if evidence.profile.is_some() && evidence.repo.is_some() && evidence.lead.is_some()
                {
                    continue;
                }
                let (profile, repo, lead) = self.ready_context(&worker);
                let mut enriched = evidence.clone();
                let mut changed = false;
                if enriched.profile.is_none() && profile.is_some() {
                    enriched.profile = profile;
                    changed = true;
                }
                if enriched.repo.is_none() && repo.is_some() {
                    enriched.repo = repo;
                    changed = true;
                }
                if enriched.lead.is_none() && lead.is_some() {
                    enriched.lead = lead;
                    changed = true;
                }
                if !changed {
                    continue;
                }
                let after = crate::pr_lifecycle::next(
                    &key,
                    &before,
                    &PrEvent::Ready {
                        worker,
                        sha: enriched.sha.clone(),
                        implementer_candidate: enriched.implementer_candidate,
                        profile: enriched.profile.clone(),
                        repo: enriched.repo.clone(),
                        lead: enriched.lead.clone(),
                        at: enriched.at,
                        gone: key
                            .rsplit_once('#')
                            .and_then(|(repo, pr)| {
                                Some(self.gone_reviewers(repo, pr.parse().ok()?))
                            })
                            .unwrap_or_default(),
                    },
                );
                if after != before {
                    self.prs.insert(key, after);
                }
            }
        }
        // A READY of the agent that was given a gone implementer's task takes the PR over (#1586).
        // Its proof is several events too, in any order, so each of them asks again.
        if matches!(
            k,
            Known::TaskAssigned(_) | Known::AgentDown(_) | Known::RetireResult(_)
        ) || matches!(k, Known::MsgSent(d) if d.kind.eq_ignore_ascii_case("READY"))
        {
            for key in self.open_pr_keys() {
                // Each move leaves one more predecessor, and none of them comes back.
                while let Some(event) = self.takeover(&key, e.ts) {
                    let before = &self.prs[&key];
                    let after = crate::pr_lifecycle::next(&key, before, &event);
                    if after == *before {
                        break;
                    }
                    self.prs.insert(key.clone(), after);
                }
            }
        }
        // A handoff's evidence is several events (spawn, result, sometimes the replaced worker's
        // READY) whose log order need not be causal. Once enough of it is present, move each
        // implementer through the same transition table, repeating for a handoff chain. The table
        // refuses a cycle, so this fixed point is finite.
        let implementer_evidence = matches!(
            k,
            Known::SpawnResult(_)
                | Known::ReviewPosted(_)
                | Known::TaskAssigned(_)
                | Known::TaskState(_)
                | Known::RetireResult(_)
                | Known::AgentUp(_)
        ) || matches!(k, Known::SpawnRequested(d) if d.replaces.is_some())
            || matches!(
                k,
                Known::MsgSent(d)
                    if e.actor.kind == ActorKind::Agent && d.kind.eq_ignore_ascii_case("READY")
            );
        // One scan of the spawns for every open PR: the loop below moves PRs, never spawns.
        let replacements = if implementer_evidence {
            self.successful_replacements()
        } else {
            BTreeMap::new()
        };
        if !replacements.is_empty() {
            loop {
                let mut moved = false;
                for key in self.open_pr_keys() {
                    let before = self.prs[&key].clone();
                    let crate::pr_lifecycle::PrLifecycle::Open(open) = &before else {
                        continue;
                    };
                    let Some(old) = open.implementer.clone() else {
                        // The same proof moves a lead author's work to its replacement (#1265).
                        let mut after = before.clone();
                        for old in &open.lead_authors {
                            if let Some(new) = replacements.get(old) {
                                let event = PrEvent::LeadAuthor {
                                    agent: new.to_string(),
                                    replaces: Some(old.clone()),
                                };
                                after = crate::pr_lifecycle::next(&key, &after, &event);
                            }
                        }
                        if after != before {
                            self.prs.insert(key, after);
                            moved = true;
                        }
                        continue;
                    };
                    let Some(new) = replacements.get(&old) else {
                        continue;
                    };
                    let Some(spawn) = crate::state::find_spawn(self, new) else {
                        continue;
                    };
                    let (profile, repo, lead) = (
                        Some(spawn.request.profile.clone()),
                        Some(spawn.request.repo.clone()),
                        self.roles
                            .get(new)
                            .and_then(|r| r.lead.clone())
                            .or_else(|| spawn.request.lead.clone())
                            .or_else(|| Some(spawn.by.clone())),
                    );
                    let after = crate::pr_lifecycle::next(
                        &key,
                        &before,
                        &PrEvent::ImplementerReplaced {
                            old,
                            new: new.to_string(),
                            profile,
                            repo,
                            lead,
                            gone: key
                                .rsplit_once('#')
                                .and_then(|(repo, pr)| {
                                    Some(self.gone_reviewers(repo, pr.parse().ok()?))
                                })
                                .unwrap_or_default(),
                        },
                    );
                    if after != before {
                        self.prs.insert(key, after);
                        moved = true;
                    }
                }
                if !moved {
                    break;
                }
            }
        }
        // Reviewer spawns and their results can likewise fold before the READY that caused them.
        // The canonical spawn table already holds both; when a due review appears, replay that
        // evidence through the same transition table. The table refuses a spawn of an older
        // same-sha attempt because its request predates the fresh READY.
        let reviewer_spawn_evidence = matches!(k, Known::SpawnRequested(_) | Known::SpawnResult(_))
            || matches!(
                k,
                Known::MsgSent(d)
                    if e.actor.kind == ActorKind::Agent && d.kind.eq_ignore_ascii_case("READY")
            );
        if reviewer_spawn_evidence {
            for key in self.open_pr_keys() {
                let before = self.prs[&key].clone();
                let crate::pr_lifecycle::PrLifecycle::Open(open) = &before else {
                    continue;
                };
                let crate::pr_lifecycle::ReviewState::Due {
                    sha, worker, since, ..
                } = &open.review
                else {
                    continue;
                };
                let mut candidates = self
                    .spawns
                    .iter()
                    .filter(|(_, sp)| {
                        sp.since >= *since
                            && crate::state::made(sp)
                            && crate::state::made_parts(&sp.request.why).is_some_and(
                                |(spawn_worker, spawn_slug, spawn_pr, spawn_sha)| {
                                    spawn_worker == *worker
                                        && Self::verdict_key(&spawn_slug, spawn_pr) == key
                                        && crate::pr_lifecycle::same_sha(&spawn_sha, sha)
                                },
                            )
                    })
                    .map(|(id, sp)| (id.clone(), sp.clone()))
                    .collect::<Vec<_>>();
                candidates.sort_by_key(|(id, sp)| (sp.since, id.clone()));
                let mut current = before.clone();
                for (id, sp) in candidates {
                    let advanced = crate::pr_lifecycle::next(
                        &key,
                        &current,
                        &PrEvent::ReviewerSpawn {
                            id: id.clone(),
                            worker: worker.clone(),
                            sha: sha.clone(),
                            task: crate::state::task_of(&sp),
                            reviewer: sp.request.agent.clone(),
                            at: sp.since,
                        },
                    );
                    if advanced == current {
                        continue;
                    }
                    current = advanced;
                    if let Some(result) = sp.result().cloned() {
                        current = crate::pr_lifecycle::next(
                            &key,
                            &current,
                            &PrEvent::ReviewerSpawnResult {
                                spawn: id,
                                ok: result.ok,
                                agent: result.agent,
                                error: result.error,
                                at: sp.answered().unwrap_or(sp.since),
                            },
                        );
                    }
                    for ev in self.reviewer_fold_evidence(&sp) {
                        current = crate::pr_lifecycle::next(&key, &current, &ev);
                    }
                    if !matches!(
                        &current,
                        crate::pr_lifecycle::PrLifecycle::Open(open)
                            if matches!(open.review, crate::pr_lifecycle::ReviewState::Due { .. })
                    ) {
                        break;
                    }
                }
                if current != before {
                    self.prs.insert(key, current);
                }
            }
        }
        // Writer evidence can land after the verdict it authorizes (replica order is not causal).
        // Re-offer a refused verdict only when this event is evidence of the writer's role,
        // review or implementer chain and predates the verdict. A promotion or reviewer spawn
        // made only after the verdict was written must not launder it into independent evidence.
        let verdict_evidence = matches!(
            k,
            Known::AgentRole(_)
                | Known::SpawnRequested(_)
                | Known::SpawnResult(_)
                | Known::TaskAssigned(_)
                | Known::AgentUp(_)
                | Known::ReviewPosted(_)
                | Known::ReviewerNamed(_)
        ) || matches!(
            k,
            Known::MsgSent(d)
                if e.actor.kind == ActorKind::Agent && d.kind.eq_ignore_ascii_case("READY")
        );
        if verdict_evidence {
            for key in self.open_pr_keys() {
                let before = self.prs[&key].clone();
                let crate::pr_lifecycle::PrLifecycle::Open(open) = &before else {
                    continue;
                };
                let crate::pr_lifecycle::VerdictState::Refused {
                    sha,
                    by,
                    at,
                    at_head,
                    ..
                } = &open.verdict
                else {
                    continue;
                };
                if ts > *at {
                    continue;
                }
                let Some((repo, pr)) = key.rsplit_once('#') else {
                    continue;
                };
                let Ok(pr) = pr.parse::<u64>() else {
                    continue;
                };
                let refused = self.verdict_refused(
                    by,
                    &crate::event::ReviewVerdict {
                        repo: repo.to_string(),
                        pr,
                        sha: sha.clone(),
                        verdict: crate::event::Verdict::Ready,
                        at_head: *at_head,
                    },
                    *at,
                );
                let after = crate::pr_lifecycle::next(
                    &key,
                    &before,
                    &crate::pr_lifecycle::PrEvent::Verdict {
                        sha: sha.clone(),
                        verdict: crate::event::Verdict::Ready,
                        by: by.clone(),
                        refused,
                        lifts_veto: self.lifts_veto(by, repo, pr, *at),
                        held: self.held_against(repo, pr, by),
                        at: *at,
                        at_head: *at_head,
                    },
                );
                if after != before {
                    self.prs.insert(key, after);
                }
            }
        }
    }
}

/// Whether `text` names the PR `key` (`<owner>/<repo>#<n>`, or `#<n>` of any repository) as a
/// whole: `o/r#12` is named neither by `o/r#123` nor by `foo/r#12`'s tail.
pub(super) fn names_pr(text: &str, key: &str) -> bool {
    let slug = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/');
    text.match_indices(key).any(|(i, m)| {
        !text[i + m.len()..].starts_with(|c: char| c.is_ascii_digit())
            && (key.starts_with('#') || !text[..i].ends_with(slug))
    })
}

/// What a reviewer spawn's `why` says before the review profile; `made` reads it back.
pub(crate) const MADE: &str = " has review = ";

/// Whether `sp` is a reviewer's spawn, as `serve` writes it (a host asks, `why` names the
/// review profile): its tree holds no work, which `retire` reads (#383).
pub fn made(sp: &crate::state::Spawn) -> bool {
    sp.by.starts_with("host:") && sp.request.why.contains(MADE)
}

/// The worker, PR and full sha a reviewer spawn's `why` carries, as `serve` writes it:
/// `<worker> READY <owner/repo>#<pr> at <sha>; profile …`.
pub(crate) fn made_parts(why: &str) -> Option<(String, String, u64, String)> {
    let (worker, rest) = why.split_once(" READY ")?;
    let (target, rest) = rest.split_once(" at ")?;
    let (slug, pr) = pr_of(target, "")?;
    let sha = rest
        .split_whitespace()
        .next()?
        .trim_end_matches(';')
        .to_ascii_lowercase();
    ((7..=40).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit())).then_some((
        worker.to_string(),
        slug,
        pr,
        sha,
    ))
}

/// The deterministic task id `serve` gives the reviewer spawn.
pub fn task_of(sp: &crate::state::Spawn) -> String {
    format!(
        "task:{}/{}",
        task_project(&sp.request.repo),
        sp.request.name
    )
}

/// What a word in a tell may be wrapped in.
pub(crate) const PUNCT: &[char] = &[',', '.', ';', ':', '(', ')', '[', ']', '`', '"', '\'', '*'];

/// The first word of `ref`, then of `text`, that names a pull request: `<owner>/<repo>#pr<n>`,
/// or `<owner>/<repo>#<n>` where `bare` takes it for one. Any repository's, since a worker may
/// open its PR in another one (a submodule's, say).
fn pr_where(reference: &str, text: &str, bare: impl Fn(&str) -> bool) -> Option<(String, u64)> {
    let part = |p: &str| {
        !p.is_empty()
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    [reference, text]
        .iter()
        .flat_map(|s| s.split_whitespace())
        .find_map(|w| {
            let (slug, n) = w.trim_matches(PUNCT).split_once('#')?;
            let (owner, repo) = slug.split_once('/')?;
            (part(owner) && part(repo)).then_some(())?;
            let n = match n.strip_prefix("pr") {
                Some(n) => n,
                None => bare(slug).then_some(n)?,
            };
            Some((slug.to_string(), n.parse().ok()?))
        })
}

/// The pull request a key or a command's argument names, `#<n>` included: for what is known to
/// name one. Free text is read by [`State::pr_in`].
pub(crate) fn pr_of(reference: &str, text: &str) -> Option<(String, u64)> {
    pr_where(reference, text, |_| true)
}

/// Whether `text` names the pull request of `key` (`#<n>`, with or without a repository) in
/// either form.
fn names_either(text: &str, key: &str) -> bool {
    names_pr(text, key) || names_pr(text, &key.replacen('#', "#pr", 1))
}

/// Whether `slug`, read as `<owner>/<repo>`, is a task of `repo` with its `task:` left out:
/// `<project>/<issue>` (#1611).
pub(crate) fn names_a_task(slug: &str, repo: &str) -> bool {
    crate::state::issue_of(&format!("task:{slug}"))
        .is_some_and(|(project, _)| project.eq_ignore_ascii_case(crate::state::task_project(repo)))
}

/// The last word of `text` that is a full commit sha (40 hex digits), lowercased. A short sha
/// would give the same commit a second reviewer name; `merge` needs the full one anyway.
pub(crate) fn sha_of(text: &str) -> Option<String> {
    text.split_whitespace()
        .map(|w| w.trim_matches(PUNCT))
        .rfind(|w| w.len() == 40 && w.chars().all(|c| c.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `<owner>/<repo>#pr<n>` is a pull request on every forge; where a repository numbers apart,
    /// `#<n>` is the issue (#2141).
    #[test]
    fn the_pr_form_is_a_pull_request_and_a_bare_number_is_an_issue_where_numbered_apart() {
        for word in ["team/app#pr2", "`team/app#pr2`", "(team/app#pr2)."] {
            let named = Some(("team/app".to_string(), 2));
            assert_eq!(pr_of(word, ""), named, "{word}");
            assert!(names_either(word, "team/app#2"), "{word}");
            assert!(names_either(word, "#2"), "{word}");
        }
        for word in ["#pr2", "app#PR2", "team/app#pr", "team/app#prx"] {
            assert_eq!(pr_of(word, ""), None, "{word}");
        }
        assert!(!names_either("team/app#pr21", "team/app#2"));
        assert!(!names_either("other-team/app#pr2", "team/app#2"));
    }

    #[test]
    fn a_hosts_word_that_a_repository_numbers_apart_stands_until_a_host_says_otherwise() {
        use crate::event::Known;
        let mut s = State::default();
        let mut say = |min: i64, apart: Option<&[&str]>| {
            let mut data = serde_json::json!({"host": "h", "disk_free": 1, "disk_total": 2,
                "agents": 0, "repos": ["Team/App"]});
            if let Some(a) = apart {
                data["numbers_apart"] = serde_json::json!(a);
            }
            let mut e = crate::state::tests::ev(
                crate::event::ActorKind::Host,
                Known::HostHealth(Box::new(serde_json::from_value(data).unwrap())),
            );
            e.ts += chrono::Duration::minutes(min);
            s.apply(&e.into_event());
            s.numbers_apart("team/app")
        };
        assert!(!say(0, None));
        assert!(say(1, Some(&["team/app"])));
        assert!(
            say(2, None),
            "a host that says nothing of it changes nothing"
        );
        assert!(!say(3, Some(&[])));
    }
    use crate::event::*;
    use crate::state::tests::{
        agent_ev, ev, from, prior_spawn_req_ev, ready_by, role, role_led, spawn_req_ev,
    };
    use std::collections::BTreeMap;

    fn pr_state_at(pr: u64, state: PrPhase, seconds: i64) -> Event {
        let mut e = ev(
            ActorKind::Host,
            Known::PrState(PrState {
                repo: "O/R".into(),
                pr,
                state,
                head: None,
                checks: None,
                review: None,
                mergeable: None,
                ci: None,
                title: None,
            }),
        )
        .into_event();
        e.ts += chrono::Duration::seconds(seconds);
        e
    }

    /// #1215: `pr.state` ends the lifecycle, whether it folds after the READY or before it.
    #[test]
    fn an_observed_end_ends_the_lifecycle_in_either_order() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let ready = ready_by("agent:h/s/dv-7", "o/r", 7, sha);
        let merged = pr_state_at(7, PrPhase::Merged, 1);
        for order in [[&ready, &merged], [&merged, &ready]] {
            let mut s = State::default();
            for e in order {
                s.apply(e);
            }
            // Before the READY there is no lifecycle yet; the READY then meets the observation.
            assert!(s.pr_merged("o/r#7"), "{:?}", s.prs);
        }
        let mut s = State::default();
        s.apply(&ready);
        s.apply(&pr_state_at(7, PrPhase::Closed, 1));
        assert!(s.pr_ended("o/r#7") && !s.pr_merged("o/r#7"));
    }

    #[test]
    fn a_handoff_replacement_continues_the_prs_lifecycle_as_its_implementer() {
        use crate::pr_lifecycle::{PrLifecycle, ReviewState};
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let new_sha = "ffffffffffffffffffffffffffffffffffffffff";
        let (a, a2) = ("agent:h/s/dv-7", "agent:h/s/dv-7-2");
        let up = |id: &str| {
            ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: id.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Working,
                    pane: Some(format!("w:{id}")),
                }),
            )
            .into_event()
        };
        let mut req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-7-2", "agent": a2, "host": "h", "session": "s", "repo": "o/r",
            "branch": "dv-7", "profile": "devin", "brief": "x", "why": "handoff"
        }))
        .unwrap();
        req.replaces = Some(a.into());
        let spawn = ev(ActorKind::Host, Known::SpawnRequested(Box::new(req))).into_event();
        let spawn_id = spawn.id.clone();
        let spawned = from(
            "host:h",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: a2.into(),
                ok: true,
                pane: Some("w:dv-7-2".into()),
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&spawn_id)
        .into_event();
        let mut s = State::default();
        // Even a lead that takes the work over is its implementer first: independence beats rank.
        s.apply(&role(a2, Level::DomainLead));
        for e in [
            up(a),
            ready_by(a, "o/r", 7, sha),
            prior_spawn_req_ev(a),
            spawn,
            up(a2),
            spawned,
        ] {
            s.apply(&e);
        }
        assert_eq!(s.implementer_of("o/r", 7), Some(a2));
        let Some(crate::pr_lifecycle::PrLifecycle::Open(open)) = s.prs.get("o/r#7") else {
            panic!("no open lifecycle")
        };
        assert_eq!(open.ready.as_ref().map(|r| r.worker.as_str()), Some(a2));
        let ReviewState::Due { worker, .. } = &open.review else {
            panic!("review not due: {:?}", open.review)
        };
        assert_eq!(worker, a2);
        // Its own next READY is the same implementer's evidence, not a second implementer's.
        s.apply(&ready_by(a2, "o/r", 7, new_sha));
        let Some(PrLifecycle::Open(open)) = s.prs.get("o/r#7") else {
            panic!("no open lifecycle")
        };
        assert_eq!(open.implementer.as_deref(), Some(a2));
        assert_eq!(open.ready.as_ref().map(|r| r.sha.as_str()), Some(new_sha));
        for writer in [a, a2] {
            assert_eq!(
                s.verdict_refused(writer, &ready_verdict(new_sha), Utc::now())
                    .as_deref(),
                Some(
                    format!(
                        "{writer} is o/r#7's implementer; the lead or the root may give the verdict"
                    )
                    .as_str()
                ),
                "a handoff must not launder either implementer's own verdict"
            );
        }
    }

    #[test]
    fn a_handoff_refuses_a_ready_verdict_its_replacement_had_already_written() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let (a, a2) = ("agent:h/s/dv-7", "agent:h/s/dv-7-2");
        let up = |id: &str| {
            ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: id.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Working,
                    pane: Some(format!("w:{id}")),
                }),
            )
            .into_event()
        };
        let mut req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-7-2", "agent": a2, "host": "h", "session": "s", "repo": "o/r",
            "branch": "dv-7", "profile": "devin", "brief": "x", "why": "handoff"
        }))
        .unwrap();
        req.replaces = Some(a.into());
        let spawn = ev(ActorKind::Host, Known::SpawnRequested(Box::new(req))).into_event();
        let spawn_id = spawn.id.clone();
        let spawned = from(
            "host:h",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: a2.into(),
                ok: true,
                pane: Some("w:dv-7-2".into()),
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&spawn_id)
        .into_event();
        let mut s = State::default();
        s.apply(&role_led(a, Level::Implementer, Some(a2)));
        s.apply(&up(a));
        s.apply(&ready_by(a, "o/r", 7, sha));
        // Before the handoff the replacement sits in the implementer's chain, so its verdict
        // counts. Once it takes the work over it is no longer independent of it.
        s.apply(&verdict_by(a2, crate::event::Verdict::Ready, sha));
        assert!(matches!(
            s.verdict_of("o/r", 7),
            Some(crate::pr_lifecycle::VerdictState::Ready { .. })
        ));
        for e in [prior_spawn_req_ev(a), spawn, up(a2), spawned] {
            s.apply(&e);
        }
        assert_eq!(s.implementer_of("o/r", 7), Some(a2));
        let Some(crate::pr_lifecycle::VerdictState::Refused { why, .. }) = s.verdict_of("o/r", 7)
        else {
            panic!(
                "the replacement's own verdict still counts: {:?}",
                s.verdict_of("o/r", 7)
            )
        };
        assert_eq!(
            why,
            &format!("{a2} is o/r#7's implementer; the lead or the root may give the verdict")
        );
    }

    #[test]
    fn only_a_successful_handoff_moves_the_implementer_even_when_events_arrive_late() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let (a, a2) = ("agent:h/s/dv-7", "agent:h/s/dv-7-2");
        let up = |id: &str| {
            ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: id.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Working,
                    pane: Some(format!("w:{id}")),
                }),
            )
            .into_event()
        };
        let spawn = |a2: &str| {
            let mut req: SpawnRequested = serde_json::from_value(serde_json::json!({
                "name": "dv-7-2", "agent": a2, "host": "h", "session": "s", "repo": "o/r",
                "branch": "dv-7", "profile": "devin", "brief": "x", "why": "handoff"
            }))
            .unwrap();
            req.replaces = Some(a.into());
            ev(ActorKind::Host, Known::SpawnRequested(Box::new(req))).into_event()
        };
        let result = |spawn: &Event, ok: bool| {
            from(
                "host:h",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: a2.into(),
                    ok,
                    pane: ok.then(|| "w:dv-7-2".into()),
                    worktree: None,
                    error: (!ok).then(|| "brief did not start".into()),
                    model: None,
                }),
            )
            .re(&spawn.id)
            .into_event()
        };
        // A failed handoff never moves the implementer, even if the replacement brief reached
        // an agent.up before the failure was answered.
        let spawn_req = spawn(a2);
        let mut failed = State::default();
        for e in [
            up(a),
            ready_by(a, "o/r", 7, sha),
            prior_spawn_req_ev(a),
            spawn_req.clone(),
            up(a2),
            result(&spawn_req, false),
        ] {
            failed.apply(&e);
        }
        assert_eq!(failed.implementer_of("o/r", 7), Some(a));
        // A READY of the replaced worker may fold after the successful handoff evidence. It is
        // the same work: the up replacement is still the implementer it binds.
        let spawn_req = spawn(a2);
        let mut late = State::default();
        for e in [
            prior_spawn_req_ev(a),
            spawn_req.clone(),
            up(a2),
            result(&spawn_req, true),
        ] {
            late.apply(&e);
        }
        late.apply(&ready_by(a, "o/r", 7, sha));
        assert_eq!(late.implementer_of("o/r", 7), Some(a2));
    }

    #[test]
    fn a_handoff_result_folded_before_its_request_still_moves_the_implementer() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let (a, a2) = ("agent:h/s/dv-7", "agent:h/s/dv-7-2");
        let mut req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-7-2", "agent": a2, "host": "h", "session": "s", "repo": "o/r",
            "branch": "dv-7", "profile": "devin", "brief": "x", "why": "handoff"
        }))
        .unwrap();
        req.replaces = Some(a.into());
        let spawn = ev(ActorKind::Host, Known::SpawnRequested(Box::new(req))).into_event();
        let result = from(
            "host:h",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: a2.into(),
                ok: true,
                pane: Some("w:dv-7-2".into()),
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&spawn.id)
        .into_event();
        let mut s = State::default();
        for e in [
            ready_by(a, "o/r", 7, sha),
            result,
            prior_spawn_req_ev(a),
            spawn,
        ] {
            s.apply(&e);
        }
        assert_eq!(
            s.implementer_of("o/r", 7),
            Some(a2),
            "the early successful handoff answer must still be evidence once its request lands"
        );
    }

    #[test]
    fn a_predecessors_late_ready_binds_the_replacement_with_the_replacements_context() {
        let old_sha = "0123456789abcdef0123456789abcdef01234567";
        let new_sha = "ffffffffffffffffffffffffffffffffffffffff";
        let (a, a2) = ("agent:h/s/dv-7", "agent:h/s/dv-7-2");
        let up = |id: &str| {
            ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: id.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Working,
                    pane: Some(format!("w:{id}")),
                }),
            )
            .into_event()
        };
        let first_ready = ready_by(a, "o/r", 7, old_sha);
        let late_ready = ready_by(a, "o/r", 7, new_sha);
        let mut req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-7-2", "agent": a2, "host": "h", "session": "s", "repo": "o/fork",
            "branch": "dv-7", "profile": "codex", "brief": "x", "why": "handoff",
            "lead": "agent:h/s/lead2"
        }))
        .unwrap();
        req.replaces = Some(a.into());
        let spawn = ev(ActorKind::Host, Known::SpawnRequested(Box::new(req))).into_event();
        let spawned = from(
            "host:h",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: a2.into(),
                ok: true,
                pane: Some("w:dv-7-2".into()),
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&spawn.id)
        .into_event();
        let mut s = State::default();
        for e in [
            up(a),
            first_ready,
            prior_spawn_req_ev(a),
            spawn,
            up(a2),
            spawned,
        ] {
            s.apply(&e);
        }
        assert_eq!(s.implementer_of("o/r", 7), Some(a2));
        s.apply(&late_ready);
        let Some(crate::pr_lifecycle::PrLifecycle::Open(open)) = s.prs.get("o/r#7") else {
            panic!("no open lifecycle")
        };
        let ready = open.ready.as_ref().expect("ready");
        assert_eq!(ready.sha, new_sha);
        assert_eq!(ready.worker, a2);
        assert_eq!(ready.profile.as_deref(), Some("codex"));
        assert_eq!(ready.repo.as_deref(), Some("o/fork"));
        assert_eq!(ready.lead.as_deref(), Some("agent:h/s/lead2"));
        let crate::pr_lifecycle::ReviewState::Due { sha, worker, .. } = &open.review else {
            panic!("review not due: {:?}", open.review)
        };
        assert_eq!(sha, new_sha);
        assert_eq!(worker, a2);
    }

    #[test]
    fn a_replacements_ready_folded_before_its_handoff_is_replayed_when_the_handoff_lands() {
        let old_sha = "0123456789abcdef0123456789abcdef01234567";
        let new_sha = "ffffffffffffffffffffffffffffffffffffffff";
        let (a, a2) = ("agent:h/s/dv-7", "agent:h/s/dv-7-2");
        let mut req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-7-2", "agent": a2, "host": "h", "session": "s", "repo": "o/r",
            "branch": "dv-7", "profile": "devin", "brief": "x", "why": "handoff"
        }))
        .unwrap();
        req.replaces = Some(a.into());
        let spawn = ev(ActorKind::Host, Known::SpawnRequested(Box::new(req))).into_event();
        let result = from(
            "host:h",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: a2.into(),
                ok: true,
                pane: Some("w:dv-7-2".into()),
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&spawn.id)
        .into_event();
        let mut s = State::default();
        s.apply(&ready_by(a, "o/r", 7, old_sha));
        s.apply(&ready_by(a2, "o/r", 7, new_sha));
        s.apply(&prior_spawn_req_ev(a));
        s.apply(&spawn);
        s.apply(&result);
        assert_eq!(s.implementer_of("o/r", 7), Some(a2));
        let Some(crate::pr_lifecycle::PrLifecycle::Open(open)) = s.prs.get("o/r#7") else {
            panic!("no open lifecycle")
        };
        let ready = open.ready.as_ref().expect("ready");
        assert_eq!(ready.worker, a2);
        assert_eq!(ready.sha, new_sha);
        assert_eq!(ready.profile.as_deref(), Some("devin"));
        assert_eq!(ready.repo.as_deref(), Some("o/r"));
        assert_eq!(ready.lead.as_deref(), Some("host:h"));
        assert!(
            matches!(
                &open.review,
                crate::pr_lifecycle::ReviewState::Due { sha, worker, .. }
                    if sha == new_sha && worker == a2
            ),
            "the replacement's earlier READY must start its own review attempt: {:?}",
            open.review
        );
    }

    #[test]
    fn a_ready_folded_before_its_workers_spawn_is_enriched_when_the_spawn_lands() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let worker = "agent:h/s/dv-7";
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-7", "agent": worker, "host": "h", "session": "s", "repo": "o/r",
            "branch": "dv-7", "profile": "devin", "brief": "x", "why": "work",
            "lead": "agent:h/s/lead"
        }))
        .unwrap();
        let spawn = ev(ActorKind::Host, Known::SpawnRequested(Box::new(req))).into_event();
        let mut s = State::default();
        s.apply(&ready_by(worker, "o/r", 7, sha));
        s.apply(&spawn);
        let ready = &s.open_pr("o/r", 7).expect("open").ready;
        let ready = ready.as_ref().expect("ready");
        assert_eq!(ready.profile.as_deref(), Some("devin"));
        assert_eq!(ready.repo.as_deref(), Some("o/r"));
        assert_eq!(ready.lead.as_deref(), Some("agent:h/s/lead"));
    }

    #[test]
    fn a_predecessors_ready_written_after_its_handoff_does_not_move_the_head_back() {
        let old_sha = "0123456789abcdef0123456789abcdef01234567";
        let new_sha = "ffffffffffffffffffffffffffffffffffffffff";
        let (old, new) = ("agent:h/s/dv-7", "agent:h/s/dv-7-2");
        let t0 = Utc::now();
        let mut first = ready_by(old, "o/r", 7, old_sha);
        first.ts = t0;
        let mut req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-7-2", "agent": new, "host": "h", "session": "s", "repo": "o/r",
            "branch": "dv-7", "profile": "devin", "brief": "x", "why": "handoff"
        }))
        .unwrap();
        req.replaces = Some(old.into());
        let mut spawn = ev(ActorKind::Host, Known::SpawnRequested(Box::new(req))).into_event();
        spawn.ts = t0 + chrono::Duration::seconds(2);
        let mut result = from(
            "host:h",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: new.into(),
                ok: true,
                pane: Some("w:dv-7-2".into()),
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&spawn.id)
        .into_event();
        result.ts = t0 + chrono::Duration::seconds(3);
        let mut replacement_ready = ready_by(new, "o/r", 7, new_sha);
        replacement_ready.ts = t0 + chrono::Duration::seconds(4);
        let mut late_old_ready = ready_by(old, "o/r", 7, old_sha);
        late_old_ready.ts = t0 + chrono::Duration::seconds(5);
        let mut s = State::default();
        for e in [
            first,
            prior_spawn_req_ev(old),
            spawn,
            result,
            replacement_ready,
            late_old_ready,
        ] {
            s.apply(&e);
        }
        let ready = s
            .open_pr("o/r", 7)
            .expect("open")
            .ready
            .as_ref()
            .expect("ready");
        assert_eq!(ready.worker, new);
        assert_eq!(
            ready.sha, new_sha,
            "a READY the predecessor wrote after the handoff must not regress the replacement's head"
        );
    }

    #[test]
    fn a_reviewer_down_folded_while_the_spawn_was_due_is_kept_when_the_spawn_lands() {
        use crate::pr_lifecycle::ReviewState;
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let worker = "agent:h/s/dv-7";
        let reviewer = "agent:h/s/s-rv7-01234567";
        let t0 = Utc::now();
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "s-rv7-01234567", "agent": reviewer, "host": "h", "session": "s",
            "repo": "o/r", "branch": "s-rv7-01234567", "profile": "sonnet", "brief": "",
            "why": format!(
                "{worker} READY o/r#7 at {sha}; profile devin has review = \"sonnet\""
            )
        }))
        .unwrap();
        let mut spawn = ev(ActorKind::Host, Known::SpawnRequested(Box::new(req))).into_event();
        spawn.ts = t0 + chrono::Duration::seconds(4);
        let mut up = from(
            "host:h",
            Known::AgentUp(AgentUp {
                agent: reviewer.into(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Working,
            }),
        )
        .into_event();
        up.ts = t0 + chrono::Duration::seconds(1);
        let session = up.id.clone();
        let mut result = from(
            "host:h",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: reviewer.into(),
                ok: true,
                pane: Some("w:s-rv7".into()),
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&spawn.id)
        .into_event();
        result.ts = t0 + chrono::Duration::seconds(2);
        let mut down = from(
            "host:h",
            Known::AgentDown(AgentDown {
                agent: reviewer.into(),
                reason: None,
                session: Some(session),
            }),
        )
        .into_event();
        down.ts = t0 + chrono::Duration::seconds(3);
        let mut ready = ready_by(worker, "o/r", 7, sha);
        ready.ts = t0;
        let down_at = down.ts;

        let mut s = State::default();
        for e in [ready, up, result, down, spawn] {
            s.apply(&e);
        }
        let ReviewState::Running { down_since, .. } = &s.open_pr("o/r", 7).expect("open").review
        else {
            panic!("not running: {:?}", s.open_pr("o/r", 7).unwrap().review)
        };
        assert_eq!(
            *down_since,
            Some(down_at),
            "the reviewer down that folded before its spawn request must start the down clock"
        );
    }

    #[test]
    fn a_finished_review_releases_a_handoff_that_waited_for_the_reviewers_independence() {
        let (mut s, reviewer, _) = running_review();
        let worker = "agent:h/s/dv-7";
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let mut req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-7-2", "agent": reviewer, "host": "h", "session": "s", "repo": "o/r",
            "branch": "dv-7", "profile": "devin", "brief": "x", "why": "handoff"
        }))
        .unwrap();
        req.replaces = Some(worker.into());
        let spawn = ev(ActorKind::Host, Known::SpawnRequested(Box::new(req))).into_event();
        let result = from(
            "host:h",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: reviewer.clone(),
                ok: true,
                pane: Some("w:dv-7-2".into()),
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&spawn.id)
        .into_event();
        s.apply(&prior_spawn_req_ev(worker));
        s.apply(&spawn);
        s.apply(&result);
        assert_eq!(
            s.implementer_of("o/r", 7),
            Some(worker),
            "the active reviewer must not inherit the work it is reviewing"
        );
        s.apply(
            &from(
                &reviewer,
                Known::ReviewPosted(ReviewPosted {
                    repo: "o/r".into(),
                    pr: 7,
                    sha: sha.into(),
                    findings: 0,
                }),
            )
            .into_event(),
        );
        assert_eq!(
            s.implementer_of("o/r", 7),
            Some(reviewer.as_str()),
            "once the review is finished, the waiting handoff must complete"
        );
    }

    #[test]
    fn a_refused_reviewer_candidate_does_not_starve_a_later_independent_spawn() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let worker = "agent:h/s/dv-7";
        let replacement = "agent:h/s/dv-7-2";
        let bad_reviewer = worker;
        let good_reviewer = "agent:h/s/s-rv7-good";
        let t0 = Utc::now();
        let reviewer_spawn = |name: &str, reviewer: &str, seconds: i64| {
            let req: SpawnRequested = serde_json::from_value(serde_json::json!({
                "name": name, "agent": reviewer, "host": "h", "session": "s",
                "repo": "o/r", "branch": name, "profile": "sonnet", "brief": "",
                "why": format!(
                    "{replacement} READY o/r#7 at {sha}; profile devin has review = \"sonnet\""
                )
            }))
            .unwrap();
            let mut spawn = ev(ActorKind::Host, Known::SpawnRequested(Box::new(req))).into_event();
            spawn.ts = t0 + chrono::Duration::seconds(seconds);
            spawn
        };
        let bad = reviewer_spawn("s-rv7-predecessor", bad_reviewer, 1);
        let good = reviewer_spawn("s-rv7-good", good_reviewer, 2);
        let mut ready = ready_by(worker, "o/r", 7, sha);
        ready.ts = t0;

        let mut handoff_req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-7-2", "agent": replacement, "host": "h", "session": "s", "repo": "o/r",
            "branch": "dv-7", "profile": "devin", "brief": "x", "why": "handoff"
        }))
        .unwrap();
        handoff_req.replaces = Some(worker.into());
        let mut handoff = ev(
            ActorKind::Host,
            Known::SpawnRequested(Box::new(handoff_req)),
        )
        .into_event();
        handoff.ts = t0 + chrono::Duration::seconds(4);
        let mut result = from(
            "host:h",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: replacement.into(),
                ok: true,
                pane: Some("w:dv-7-2".into()),
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&handoff.id)
        .into_event();
        result.ts = t0 + chrono::Duration::seconds(5);
        // The degenerate reviewer spawn is itself an earlier incarnation of the same agent id.
        // Spawn the worker once more after it; that current incarnation is what the handoff
        // replaces under incarnation-scoped authority.
        let mut worker_spawn = spawn_req_ev(worker, None);
        worker_spawn.ts = t0 + chrono::Duration::seconds(3);

        let mut s = State::default();
        for e in [bad, good, ready, worker_spawn, handoff, result] {
            s.apply(&e);
        }
        let Some(crate::pr_lifecycle::PrLifecycle::Open(open)) = s.prs.get("o/r#7") else {
            panic!("no open lifecycle")
        };
        assert!(
            matches!(
                &open.review,
                crate::pr_lifecycle::ReviewState::Requested { reviewer, .. }
                    if reviewer == good_reviewer
            ),
            "the refused predecessor candidate must not starve the later independent reviewer: {:?}",
            open.review
        );
    }

    #[test]
    fn a_verdict_written_before_the_reviewers_spawn_succeeded_stays_refused() {
        use crate::pr_lifecycle::VerdictState;
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let worker = "agent:h/s/dv-7";
        let reviewer = "agent:h/s/s-rv7-01234567";
        let t0 = Utc::now();
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "s-rv7-01234567", "agent": reviewer, "host": "h", "session": "s",
            "repo": "o/r", "branch": "s-rv7-01234567", "profile": "sonnet", "brief": "",
            "why": format!(
                "{worker} READY o/r#7 at {sha}; profile devin has review = \"sonnet\""
            )
        }))
        .unwrap();
        let mut spawn = ev(ActorKind::Host, Known::SpawnRequested(Box::new(req))).into_event();
        spawn.ts = t0 + chrono::Duration::seconds(1);
        let mut result = from(
            "host:h",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: reviewer.into(),
                ok: true,
                pane: Some("w:s-rv7".into()),
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&spawn.id)
        .into_event();
        result.ts = t0 + chrono::Duration::seconds(3);
        let mut ready = ready_by(worker, "o/r", 7, sha);
        ready.ts = t0;
        let mut early_verdict = verdict_by(reviewer, crate::event::Verdict::Ready, sha);
        early_verdict.ts = t0 + chrono::Duration::seconds(2);
        let mut late_verdict = verdict_by(reviewer, crate::event::Verdict::Ready, sha);
        late_verdict.ts = t0 + chrono::Duration::seconds(4);

        let mut s = State::default();
        // Replica order is not causal: the later result folds before the earlier verdict.
        for e in [ready, spawn, result, early_verdict] {
            s.apply(&e);
        }
        let open = s.open_pr("o/r", 7).expect("open");
        assert!(
            matches!(&open.verdict, VerdictState::Refused { by, .. } if by == reviewer),
            "a verdict written before the reviewer spawn succeeded must not count: {:?}",
            open.verdict
        );
        s.apply(&late_verdict);
        let open = s.open_pr("o/r", 7).expect("open");
        assert!(
            matches!(&open.verdict, VerdictState::Ready { by, .. } if by == reviewer),
            "a verdict written after the reviewer spawn succeeded must count: {:?}",
            open.verdict
        );
    }

    #[test]
    fn reviewer_evidence_folded_before_its_ready_is_replayed_when_the_ready_lands() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let reviewer = "agent:h/s/s-rv7-01234567";
        let t0 = Utc::now();
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "s-rv7-01234567", "agent": reviewer, "host": "h", "session": "s",
            "repo": "o/r", "branch": "s-rv7-01234567", "profile": "sonnet", "brief": "",
            "why": format!(
                "agent:h/s/dv-7 READY o/r#7 at {sha}; profile devin has review = \"sonnet\""
            )
        }))
        .unwrap();
        let mut spawn = ev(ActorKind::Host, Known::SpawnRequested(Box::new(req))).into_event();
        spawn.ts = t0 + chrono::Duration::seconds(1);
        let mut result = from(
            "host:h",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: reviewer.into(),
                ok: true,
                pane: Some("w:s-rv7".into()),
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&spawn.id)
        .into_event();
        result.ts = t0 + chrono::Duration::seconds(2);
        let mut posted = ev(
            ActorKind::Agent,
            Known::ReviewPosted(ReviewPosted {
                repo: "o/r".into(),
                pr: 7,
                sha: sha.into(),
                findings: 2,
            }),
        );
        posted.actor.id = reviewer.into();
        let mut posted = posted.into_event();
        posted.ts = t0 + chrono::Duration::seconds(3);
        let mut ready = ready_by("agent:h/s/dv-7", "o/r", 7, sha);
        ready.ts = t0;
        let mut s = State::default();
        // Replica order is not causal: the post and spawn chain can arrive before the READY.
        for e in [posted, spawn, result, ready] {
            s.apply(&e);
        }
        let Some(crate::pr_lifecycle::PrLifecycle::Open(open)) = s.prs.get("o/r#7") else {
            panic!("no open lifecycle")
        };
        assert!(
            matches!(
                open.review,
                crate::pr_lifecycle::ReviewState::Reviewed { findings: 2, .. }
            ),
            "the successful attempt's folded post must count: {:?}",
            open.review
        );
    }

    /// A reviewer's closed task or accepted retire that folded before its READY is one-shot
    /// lifecycle evidence: the replay when the READY lands must apply it again, or the review
    /// stays running forever.
    #[test]
    fn a_reviewers_closed_task_or_retire_folded_before_its_ready_ends_the_review() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let reviewer = "agent:h/s/s-rv7-01234567";
        let t0 = Utc::now();
        let at = |mut e: Event, secs| {
            e.ts = t0 + chrono::Duration::seconds(secs);
            e
        };
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "s-rv7-01234567", "agent": reviewer, "host": "h", "session": "s",
            "repo": "o/r", "branch": "s-rv7-01234567", "profile": "sonnet", "brief": "",
            "why": format!(
                "agent:h/s/dv-7 READY o/r#7 at {sha}; profile devin has review = \"sonnet\""
            )
        }))
        .unwrap();
        let spawn = at(
            ev(ActorKind::Host, Known::SpawnRequested(Box::new(req))).into_event(),
            1,
        );
        let result = at(
            from(
                "host:h",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: reviewer.into(),
                    ok: true,
                    pane: Some("w:s-rv7".into()),
                    worktree: None,
                    error: None,
                    model: None,
                }),
            )
            .re(&spawn.id)
            .into_event(),
            2,
        );
        let task = "task:r/s-rv7-01234567";
        let created = at(
            from(
                "host:h",
                Known::TaskCreated(TaskCreated {
                    title: "review o/r#7 at 01234567".into(),
                    url: None,
                }),
            )
            .task(task)
            .into_event(),
            3,
        );
        let done = at(
            from(
                reviewer,
                Known::TaskState(TaskStateChanged {
                    state: crate::event::TaskState::Completed,
                    reason: None,
                }),
            )
            .task(task)
            .into_event(),
            4,
        );
        let retire = at(
            from(
                "agent:h/s/lead",
                Known::RetireRequested(RetireRequested {
                    agent: reviewer.into(),
                    host: "h".into(),
                    decide: None,
                    rule: None,
                    replace_lead: None,
                }),
            )
            .into_event(),
            3,
        );
        let retired = at(
            from(
                "host:h",
                Known::RetireResult(RetireResult::new(
                    reviewer.into(),
                    crate::event::RetireOutcome::Retired,
                    "retired".into(),
                )),
            )
            .re(&retire.id)
            .into_event(),
            4,
        );
        let ready = at(ready_by("agent:h/s/dv-7", "o/r", 7, sha), 0);
        for (log, why) in [
            (
                vec![spawn.clone(), result.clone(), created, done, ready.clone()],
                "its task is closed",
            ),
            (
                vec![spawn, result, retire, retired, ready],
                "its agent is retired",
            ),
        ] {
            let s = State::fold(&log);
            let Some(crate::pr_lifecycle::ReviewState::Gone { why: got, .. }) =
                s.open_pr("o/r", 7).map(|o| &o.review)
            else {
                panic!("{why}: {:?}", s.open_pr("o/r", 7))
            };
            assert_eq!(got, why);
        }
    }

    #[test]
    fn a_reviewer_result_folded_before_its_request_still_runs_the_review() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let reviewer = "agent:h/s/s-rv7-01234567";
        let t0 = Utc::now();
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "s-rv7-01234567", "agent": reviewer, "host": "h", "session": "s",
            "repo": "o/r", "branch": "s-rv7-01234567", "profile": "sonnet", "brief": "",
            "why": format!(
                "agent:h/s/dv-7 READY o/r#7 at {sha}; profile devin has review = \"sonnet\""
            )
        }))
        .unwrap();
        let mut spawn = ev(ActorKind::Host, Known::SpawnRequested(Box::new(req))).into_event();
        spawn.ts = t0 + chrono::Duration::seconds(2);
        let mut result = from(
            "host:h",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: reviewer.into(),
                ok: true,
                pane: Some("w:s-rv7".into()),
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&spawn.id)
        .into_event();
        result.ts = t0 + chrono::Duration::seconds(1);
        let mut ready = ready_by("agent:h/s/dv-7", "o/r", 7, sha);
        ready.ts = t0;
        for order in [
            [ready.clone(), result.clone(), spawn.clone()],
            [result, spawn, ready],
        ] {
            let mut s = State::default();
            for e in order {
                s.apply(&e);
            }
            let Some(crate::pr_lifecycle::PrLifecycle::Open(open)) = s.prs.get("o/r#7") else {
                panic!("no open lifecycle")
            };
            assert!(
                matches!(
                    open.review,
                    crate::pr_lifecycle::ReviewState::Running { .. }
                ),
                "the early result must move the review beyond Requested: {:?}",
                open.review
            );
        }
    }

    #[test]
    fn a_finished_attempts_spawn_is_not_replayed_into_a_fresh_same_sha_ready() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let reviewer = "agent:h/s/s-rv7-01234567";
        let t0 = Utc::now();
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "s-rv7-01234567", "agent": reviewer, "host": "h", "session": "s",
            "repo": "o/r", "branch": "s-rv7-01234567", "profile": "sonnet", "brief": "",
            "why": format!(
                "agent:h/s/dv-7 READY o/r#7 at {sha}; profile devin has review = \"sonnet\""
            )
        }))
        .unwrap();
        let mut first_ready = ready_by("agent:h/s/dv-7", "o/r", 7, sha);
        first_ready.ts = t0;
        let mut spawn = ev(ActorKind::Host, Known::SpawnRequested(Box::new(req))).into_event();
        spawn.ts = t0 + chrono::Duration::seconds(1);
        let mut failed = from(
            "host:h",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: reviewer.into(),
                ok: false,
                pane: None,
                worktree: None,
                error: Some("brief did not start".into()),
                model: None,
            }),
        )
        .re(&spawn.id)
        .into_event();
        failed.ts = t0 + chrono::Duration::seconds(2);
        let mut second_ready = ready_by("agent:h/s/dv-7", "o/r", 7, sha);
        second_ready.ts = t0 + chrono::Duration::seconds(3);
        let mut s = State::default();
        for e in [first_ready, spawn, failed, second_ready] {
            s.apply(&e);
        }
        let Some(crate::pr_lifecycle::PrLifecycle::Open(open)) = s.prs.get("o/r#7") else {
            panic!("no open lifecycle")
        };
        assert!(
            matches!(open.review, crate::pr_lifecycle::ReviewState::Due { .. }),
            "the old attempt must not satisfy or close the new one: {:?}",
            open.review
        );
    }

    fn verdict_by(agent: &str, verdict: crate::event::Verdict, sha: &str) -> Event {
        verdict_at(agent, "o/r", verdict, sha)
    }

    fn verdict_at(agent: &str, repo: &str, verdict: crate::event::Verdict, sha: &str) -> Event {
        let mut e = ev(
            ActorKind::Agent,
            Known::ReviewVerdict(ReviewVerdict {
                repo: repo.into(),
                pr: 7,
                sha: sha.into(),
                verdict,
                at_head: None,
            }),
        );
        e.actor.id = agent.into();
        e.into_event()
    }

    fn ready_verdict(sha: &str) -> ReviewVerdict {
        ReviewVerdict {
            repo: "o/r".into(),
            pr: 7,
            sha: sha.into(),
            verdict: crate::event::Verdict::Ready,
            at_head: None,
        }
    }

    #[test]
    fn a_verdict_events_at_head_reaches_the_fold() {
        let (old, new) = (
            "0123456789abcdef0123456789abcdef01234567",
            "ffffffffffffffffffffffffffffffffffffffff",
        );
        let lead = "agent:h/s/lead";
        let mut s = State::default();
        s.apply(&role(lead, Level::DomainLead));
        s.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, old));
        s.apply(&verdict_by(lead, crate::event::Verdict::Ready, old));
        let mut e = verdict_by(lead, crate::event::Verdict::Ready, new);
        let crate::event::Body::Known(Known::ReviewVerdict(d)) = &mut e.body else {
            panic!("not a verdict")
        };
        d.at_head = Some(true);
        s.apply(&e);
        assert!(matches!(
            s.verdict_of("o/r", 7),
            Some(crate::pr_lifecycle::VerdictState::Ready { sha, .. }) if sha == new
        ));
    }

    /// The canonical verdict flattened for assertions that predate the lifecycle enum.
    #[derive(Debug)]
    struct KeptVerdict {
        verdict: crate::event::Verdict,
        by: String,
        refused: Option<String>,
    }

    fn kept_verdict(s: &State) -> KeptVerdict {
        use crate::pr_lifecycle::VerdictState;
        match s.verdict_of("o/r", 7).expect("a verdict") {
            VerdictState::Ready { by, .. } => KeptVerdict {
                verdict: crate::event::Verdict::Ready,
                by: by.clone(),
                refused: None,
            },
            VerdictState::Changes { by, .. } => KeptVerdict {
                verdict: crate::event::Verdict::Changes,
                by: by.clone(),
                refused: None,
            },
            VerdictState::Refused { by, why, .. } => KeptVerdict {
                verdict: crate::event::Verdict::Ready,
                by: by.clone(),
                refused: Some(why.clone()),
            },
            VerdictState::None => panic!("no verdict"),
        }
    }

    #[test]
    fn an_implementer_that_spawns_a_helper_still_may_not_approve_its_own_pr() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let mut s = State::default();
        s.apply(&role_led(
            "agent:h/s/x",
            Level::Implementer,
            Some("agent:h/s/root"),
        ));
        s.apply(&ready_by("agent:h/s/x", "o/r", 7, sha));
        // The host's role for x's helper names x as its lead.
        s.apply(&role_led(
            "agent:h/s/help",
            Level::Implementer,
            Some("agent:h/s/x"),
        ));
        assert_eq!(s.implementer_of("o/r", 7), Some("agent:h/s/x"));
        assert!(
            s.verdict_refused("agent:h/s/x", &ready_verdict(sha), Utc::now())
                .is_some()
        );
        // Nor does its helper's later READY move the binding off it (#516's review).
        s.apply(&ready_by("agent:h/s/help", "o/r", 7, sha));
        assert_eq!(s.implementer_of("o/r", 7), Some("agent:h/s/x"));
        assert!(
            s.verdict_refused("agent:h/s/x", &ready_verdict(sha), Utc::now())
                .is_some()
        );
    }

    const PR_SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    /// A root and two leads; nobody has sent a READY tell on o/r#7.
    fn leads() -> State {
        let mut s = State::default();
        s.apply(&role("agent:h/s/root", Level::RootCoordinator));
        for lead in ["agent:h/s/lead", "agent:h/s/other"] {
            s.apply(&role_led(lead, Level::DomainLead, Some("agent:h/s/root")));
        }
        s
    }

    fn refusal(s: &State, who: &str) -> Option<String> {
        s.verdict_refused(who, &ready_verdict(PR_SHA), Utc::now())
    }

    fn naming(by: &str, reviewer: &str) -> Event {
        let mut e = ev(
            ActorKind::Agent,
            Known::ReviewerNamed(crate::event::ReviewerNamed {
                repo: "o/r".into(),
                pr: 7,
                reviewer: reviewer.into(),
            }),
        );
        e.actor.id = by.into();
        e.into_event()
    }

    /// A spawn by `by` with its ok answer: a replacement of `replaces`, or a reviewer of o/r#7.
    fn spawned(by: &str, agent: &str, replaces: Option<&str>) -> [Event; 2] {
        let name = agent.rsplit('/').next().unwrap();
        let mut request: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": name, "agent": agent, "host": "h", "session": "s", "repo": "o/r",
            "branch": name, "profile": "reviewer", "brief": "x",
            "why": "Review PR #7 at 01234567"
        }))
        .unwrap();
        if let Some(old) = replaces {
            request.replaces = Some(old.into());
            request.profile = "claude".into();
            request.why = "handoff".into();
        }
        let mut req = ev(ActorKind::Agent, Known::SpawnRequested(Box::new(request)));
        req.actor.id = by.into();
        let req = req.into_event();
        let result = from(
            "host:h",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: agent.into(),
                ok: true,
                pane: None,
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&req.id)
        .into_event();
        [req, result]
    }

    fn posted(by: &str, sha: &str) -> Event {
        let mut e = ev(
            ActorKind::Agent,
            Known::ReviewPosted(crate::event::ReviewPosted {
                repo: "o/r".into(),
                pr: 7,
                sha: sha.into(),
                findings: 0,
            }),
        );
        e.actor.id = by.into();
        e.into_event()
    }

    const RV: [&str; 2] = ["agent:h/s/rv-1", "agent:h/s/rv-2"];

    /// o/r#7 with a READY, and both of `RV` spawned, up and named, one after the other.
    fn two_asked() -> State {
        let mut s = leads();
        s.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, PR_SHA));
        for rv in RV {
            for e in spawned("agent:h/s/lead", rv, None) {
                s.apply(&e);
            }
            s.apply(&agent_up(rv));
            s.apply(&naming("agent:h/s/lead", rv));
        }
        s
    }

    /// Who is waited for at `head`, and whether its time is over at `now`.
    fn waited(s: &State, head: &str, now: DateTime<Utc>) -> Vec<(String, bool)> {
        let read = s.reviewing("o/r", 7, head, now);
        let read = read.map(|(_, r)| r).unwrap_or_default();
        read.into_iter().map(|r| (r.agent, r.until < now)).collect()
    }

    /// #2830: one posted review settles the sha and says nothing of the others asked at it. A
    /// naming replaced by a newer one still counts.
    #[test]
    fn everybody_asked_at_the_readys_sha_is_waited_for_until_it_answers() {
        let moved = "ffffffffffffffffffffffffffffffffffffffff";
        let other = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
        let is = |rv: &str| (rv.to_string(), false);
        let mut s = two_asked();
        assert_eq!(waited(&s, PR_SHA, Utc::now()), [is(RV[0]), is(RV[1])]);
        s.apply(&posted(RV[1], PR_SHA));
        let open = s.open_pr("o/r", 7).unwrap();
        assert!(matches!(
            open.review,
            crate::pr_lifecycle::ReviewState::Reviewed { .. }
        ));
        assert_eq!(waited(&s, PR_SHA, Utc::now()), [is(RV[0])]);

        // Its answer: at the READY's sha, or at the head about to be merged, and at no other.
        for (sha, head, answers) in [
            (PR_SHA, PR_SHA, true),
            (PR_SHA, moved, true),
            (moved, moved, true),
            (moved, PR_SHA, false),
            (other, moved, false),
        ] {
            for event in [posted(RV[0], sha), verdict_by_agent(RV[0], sha)] {
                let mut s = s.clone();
                s.apply(&event);
                let left = waited(&s, head, Utc::now());
                assert_eq!(left.is_empty(), answers, "{sha} at {head}: {left:?}");
            }
        }

        // A READY at another sha asks only whoever is named now.
        s.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, moved));
        assert_eq!(waited(&s, moved, Utc::now()), [is(RV[1])]);
        s.apply(&posted(RV[0], PR_SHA));
        assert_eq!(waited(&s, moved, Utc::now()), [is(RV[1])]);
    }

    #[test]
    fn a_reviewer_is_waited_for_thirty_minutes_once_it_is_up_and_not_when_it_is_gone() {
        let second = chrono::Duration::seconds(1);
        let mut s = two_asked();
        s.apply(&posted(RV[1], PR_SHA));
        let until = s.reviewing("o/r", 7, PR_SHA, Utc::now()).unwrap().1[0].until;
        let asked = s.open_pr("o/r", 7).unwrap().asked[0].at;
        assert_eq!(until, asked + REVIEW_WAIT);
        assert_eq!(waited(&s, PR_SHA, until), [(RV[0].to_string(), false)]);
        // Past it, it is still named: the merge says for whom it waited no longer.
        assert_eq!(
            waited(&s, PR_SHA, until + second),
            [(RV[0].to_string(), true)]
        );
        // Blocked, or not readable: it may hold a finding.
        for state in [AgentState::Blocked, AgentState::Unknown] {
            let mut s = s.clone();
            s.agents.get_mut(RV[0]).unwrap().state = state;
            assert_eq!(waited(&s, PR_SHA, Utc::now()).len(), 1);
        }
        // Down: it may be back within ten minutes, then it is gone.
        let mut down = s.clone();
        let mut e = ev(
            ActorKind::Host,
            Known::AgentDown(crate::event::AgentDown {
                agent: RV[0].into(),
                reason: Some("closed".into()),
                session: None,
            }),
        );
        e.actor.id = "host:h".into();
        let e = e.into_event();
        down.apply(&e);
        assert!(!down.agents.contains_key(RV[0]));
        assert_eq!(waited(&down, PR_SHA, e.ts + second).len(), 1);
        assert!(waited(&down, PR_SHA, e.ts + crate::state::GONE_AFTER).is_empty());
        // Its author now: nobody waits for an author.
        let mut author = s.clone();
        if let Some(crate::pr_lifecycle::PrLifecycle::Open(open)) = author.prs.get_mut("o/r#7") {
            open.implementer_predecessors.push(RV[0].into());
        }
        assert!(waited(&author, PR_SHA, Utc::now()).is_empty());
        // A state of an older hub names nobody.
        if let Some(crate::pr_lifecycle::PrLifecycle::Open(open)) = s.prs.get_mut("o/r#7") {
            open.asked.clear();
        }
        assert_eq!(s.reviewing("o/r", 7, PR_SHA, Utc::now()), None);
    }

    /// #2830: what a queued `--reviews` spawn asks before it starts one more.
    #[test]
    fn a_review_is_taken_while_somebody_reads_it_and_once_it_is_answered() {
        let names = |rv: &[&str]| rv.iter().map(|r| r.to_string()).collect::<Vec<_>>();
        let taken = |s: &State, now| s.review_taken("o/r", 7, now);
        let reads = |rv: &[&str]| Some((PR_SHA.to_string(), ReviewTaken::Reading(names(rv))));
        let answered = |rv: &[&str]| Some((PR_SHA.to_string(), ReviewTaken::Reviewed(names(rv))));
        let mut s = leads();
        assert_eq!(taken(&s, Utc::now()), None, "no pull request");
        s.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, PR_SHA));
        assert_eq!(taken(&s, Utc::now()), None, "nobody asked");

        let mut s = two_asked();
        assert_eq!(taken(&s, Utc::now()), reads(&RV));
        // Silent past its time: the merge waits no longer, and a replacement may start.
        let late = Utc::now() + REVIEW_WAIT + chrono::Duration::minutes(1);
        assert_eq!(taken(&s, late), None);
        // Gone: an empty list of readers does not say that it is reviewed.
        let mut gone = s.clone();
        for rv in RV {
            let mut e = ev(
                ActorKind::Host,
                Known::AgentDown(crate::event::AgentDown {
                    agent: rv.into(),
                    reason: Some("closed".into()),
                    session: None,
                }),
            );
            e.actor.id = "host:h".into();
            gone.apply(&e.into_event());
        }
        let after = Utc::now() + crate::state::GONE_AFTER;
        let (_, left) = gone.reviewing("o/r", 7, PR_SHA, after).unwrap();
        assert!(left.is_empty());
        assert_eq!(taken(&gone, after), None);

        s.apply(&posted(RV[1], PR_SHA));
        assert_eq!(taken(&s, Utc::now()), reads(&RV[..1]), "one still reads");
        assert_eq!(taken(&s, late), answered(&RV[1..]), "the other is silent");
        // A READY at another sha owes a new review.
        let mut moved = s.clone();
        let next = "ffffffffffffffffffffffffffffffffffffffff";
        moved.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, next));
        let read = ReviewTaken::Reading(names(&RV[1..]));
        assert_eq!(taken(&moved, Utc::now()), Some((next.into(), read)));
        assert_eq!(taken(&moved, late), None);
        s.apply(&posted(RV[0], PR_SHA));
        assert_eq!(taken(&s, Utc::now()), answered(&RV));
    }

    /// #2830: one that says it does not review is waited for no longer, and has reviewed nothing:
    /// only whoever posted is named, and where nobody did a queued reviewer starts.
    #[test]
    fn a_reviewer_that_stopped_has_not_reviewed() {
        let (with_spawn, own, _) = running_review();
        let (id, spawn) = with_spawn.spawns.iter().next().unwrap();
        let mut s = leads();
        s.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, PR_SHA));
        let request = Known::SpawnRequested(Box::new(spawn.request.clone()));
        let mut req = ev(ActorKind::Host, request);
        req.id = id.clone();
        s.apply(&req.into_event());
        s.apply(&agent_up(&own));
        let stop = Known::MsgSent(crate::event::MsgSent {
            to: "agent:h/s/lead".into(),
            kind: "BLOCKED".into(),
            reference: "o/r#7".into(),
            text: "HEAD is aaaa1111aaaa1111, not 01234567: not reviewed".into(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        let stop = from(&own, stop).into_event();
        s.apply(&stop);
        let asked = &s.open_pr("o/r", 7).unwrap().asked;
        assert!(asked[0].agent == own && asked[0].answered(&[PR_SHA]));
        assert_eq!(s.review_taken("o/r", 7, Utc::now()), None);

        s.apply(&agent_up(RV[0]));
        s.apply(&naming("agent:h/s/lead", RV[0]));
        let taken = |s: &State| s.review_taken("o/r", 7, Utc::now()).map(|(_, t)| t);
        let second = || vec![RV[0].to_string()];
        assert_eq!(taken(&s), Some(ReviewTaken::Reading(second())));
        s.apply(&posted(RV[0], PR_SHA));
        assert_eq!(taken(&s), Some(ReviewTaken::Reviewed(second())));
    }

    #[test]
    fn a_reviewer_that_starts_is_waited_for_as_long_as_a_start_takes() {
        let mut s = leads();
        s.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, PR_SHA));
        let [req, mut ok] = spawned("agent:h/s/lead", RV[0], None);
        ok.ts += chrono::Duration::minutes(5);
        s.apply(&req);
        s.apply(&naming("agent:h/s/lead", RV[0]));
        let end = req.ts + crate::state::REQUEST_MAX_AGE;
        let (_, read) = s.reviewing("o/r", 7, PR_SHA, end).unwrap();
        assert_eq!(
            read,
            [Reading {
                agent: RV[0].into(),
                until: end,
                starting: true
            }]
        );
        let late = end + chrono::Duration::seconds(1);
        assert!(waited(&s, PR_SHA, late).is_empty(), "it never came");
        // Up: thirty minutes from then, not from the naming.
        s.apply(&ok);
        s.apply(&agent_up(RV[0]));
        let (_, read) = s.reviewing("o/r", 7, PR_SHA, Utc::now()).unwrap();
        assert_eq!(
            (read[0].until, read[0].starting),
            (ok.ts + REVIEW_WAIT, false)
        );
    }

    /// Also when its spawn folds after the named one's post settled the sha.
    #[test]
    fn the_hosts_own_reviewer_is_waited_for_beside_the_named_one_that_posted() {
        let (with_spawn, own, _) = running_review();
        let (id, spawn) = with_spawn.spawns.iter().next().unwrap();
        for settled_first in [true, false] {
            let mut s = leads();
            s.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, PR_SHA));
            let mut req = ev(
                ActorKind::Host,
                Known::SpawnRequested(Box::new(spawn.request.clone())),
            );
            req.id = id.clone();
            let req = req.into_event();
            let others = [
                agent_up(RV[0]),
                naming("agent:h/s/lead", RV[0]),
                posted(RV[0], PR_SHA),
            ];
            if !settled_first {
                s.apply(&req);
            }
            others.iter().for_each(|e| s.apply(e));
            if settled_first {
                s.apply(&req);
            }
            s.apply(&agent_up(&own));
            assert_eq!(waited(&s, PR_SHA, Utc::now()), [(own.clone(), false)]);
            s.apply(&posted(&own, PR_SHA));
            assert!(waited(&s, PR_SHA, Utc::now()).is_empty());
        }
    }

    #[test]
    fn the_list_of_those_asked_is_bounded_and_the_oldest_goes_first() {
        let mut s = leads();
        s.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, PR_SHA));
        for n in 0..10 {
            s.apply(&naming("agent:h/s/lead", &format!("agent:h/s/rv-{n}")));
        }
        for n in 0..6 {
            s.apply(&posted("agent:h/s/rv-9", &format!("{n}").repeat(40)));
        }
        let asked = &s.open_pr("o/r", 7).unwrap().asked;
        assert_eq!(
            (asked.len(), asked[0].agent.as_str()),
            (8, "agent:h/s/rv-2")
        );
        assert_eq!(asked[7].said.len(), 4);
    }

    fn agent_up(id: &str) -> Event {
        ev(
            ActorKind::Host,
            Known::AgentUp(AgentUp {
                agent: id.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Working,
                pane: Some(format!("w:{id}")),
            }),
        )
        .into_event()
    }

    /// What a host reported of the tree `path`: its HEAD.
    fn tree_at(path: &str, head: &str) -> crate::event::WorktreeState {
        serde_json::from_value(serde_json::json!({
            "host": "h", "path": path, "repo": "/r", "head": head,
            "unpushed": 0, "dirty": 0, "files": [], "last_commit": Utc::now()
        }))
        .unwrap()
    }

    /// #2252, as on #2243: the worker wrote the PR and never told READY, its tree had the head and
    /// moved on, and its lead was about to tell it.
    #[test]
    fn a_leads_ready_is_the_workers_to_send_while_its_tree_had_the_head() {
        const MOVED: &str = "ffffffffffffffffffffffffffffffffffffffff";
        let (lead, dv, two) = ("agent:h/s/lead", "agent:h/s/dv", "agent:h/s/two");
        let mut s = leads();
        for id in [dv, two] {
            s.apply(&role_led(id, Level::Implementer, Some(lead)));
        }
        for (id, tree) in [(lead, "/t/lead"), (dv, "/t/dv"), (two, "/t/two")] {
            s.apply(&agent_up(id));
            s.first_cwd.insert(id.into(), tree.into());
        }
        let had = [tree_at("/t/dv", PR_SHA), tree_at("/t/dv", MOVED)];
        let asked = |s: &State, teller: &str, seen: &[crate::event::WorktreeState]| {
            s.ready_owner("o/r", 7, teller, PR_SHA, seen)
                .map(str::to_string)
        };
        assert_eq!(asked(&s, lead, &had).as_deref(), Some(dv));
        assert_eq!(
            asked(&s, "agent:h/s/root", &had).as_deref(),
            Some(dv),
            "the root is above it too"
        );
        // Everything else leaves the tell as it was: a lead with no such worker below, a worker's
        // own tell, no tree at the sha, the teller's tree at it, two workers' trees.
        assert_eq!(asked(&s, "agent:h/s/other", &had), None);
        assert_eq!(asked(&s, dv, &had), None);
        assert_eq!(asked(&s, lead, &had[1..]), None);
        for also in ["/t/lead", "/t/two"] {
            let seen = [had[0].clone(), tree_at(also, PR_SHA)];
            assert_eq!(asked(&s, lead, &seen), None, "{also}");
        }
        // A worker that is down could not send it.
        let mut down = s.clone();
        down.agents.remove(dv);
        assert_eq!(asked(&down, lead, &had), None);
        // It sends it: it is the implementer, its lead may judge, and tell asks no more.
        s.apply(&ready_by(dv, "o/r", 7, PR_SHA));
        assert_eq!(asked(&s, lead, &had), None);
        s.apply(&ready_by(lead, "o/r", 7, PR_SHA));
        assert_eq!(s.implementer_of("o/r", 7), Some(dv));
        assert_eq!(refusal(&s, lead), None);
        assert!(refusal(&s, dv).is_some(), "never its own");
        assert!(
            crate::setup::BRIEF.contains("Your own READY is"),
            "the brief says whose READY binds"
        );
    }

    /// #1265: a lead that sent the READY tell of a PR with no implementer is its author, also
    /// after it goes down; an independent lead and the root are not.
    #[test]
    fn a_lead_that_sent_the_ready_tell_of_its_own_pr_cannot_approve_it() {
        let mut s = leads();
        s.apply(&ready_by("agent:h/s/lead", "o/r", 7, PR_SHA));
        assert_eq!(s.implementer_of("o/r", 7), None);
        for down in [false, true] {
            if down {
                let gone = Known::AgentDown(crate::event::AgentDown {
                    agent: "agent:h/s/lead".into(),
                    reason: None,
                    session: None,
                });
                s.apply(&from("host:h", gone).into_event());
            }
            let why = refusal(&s, "agent:h/s/lead").expect("the author's verdict is refused");
            assert!(why.contains("agent:h/s/lead is o/r#7's author"), "{why}");
            assert_eq!(refusal(&s, "agent:h/s/other"), None);
            assert_eq!(refusal(&s, "agent:h/s/root"), None);
        }
        // Its CHANGES still counts: a veto is anyone's.
        let mut changes = ready_verdict(PR_SHA);
        changes.verdict = crate::event::Verdict::Changes;
        assert_eq!(
            s.verdict_refused("agent:h/s/lead", &changes, Utc::now()),
            None
        );
    }

    /// #1265: a lead that passes its worker's READY on is not the author, whichever tell folds
    /// first and whether it gives its verdict before or after its own tell.
    #[test]
    fn a_lead_that_relays_its_workers_ready_may_approve_it() {
        let (dv, lead) = ("agent:h/s/dv", "agent:h/s/lead");
        for order in [
            ["worker", "relay", "verdict"],
            ["relay", "worker", "verdict"],
            ["worker", "verdict", "relay"],
        ] {
            // The roles first: a verdict counts by the rank its writer held when it wrote it.
            let mut s = leads();
            for step in order {
                s.apply(&match step {
                    "worker" => ready_by(dv, "o/r", 7, PR_SHA),
                    "relay" => ready_by(lead, "o/r", 7, PR_SHA),
                    _ => verdict_by(lead, crate::event::Verdict::Ready, PR_SHA),
                });
            }
            assert_eq!(s.implementer_of("o/r", 7), Some(dv));
            assert!(
                matches!(
                    s.verdict_of("o/r", 7),
                    Some(crate::pr_lifecycle::VerdictState::Ready { by, .. }) if by == lead
                ),
                "{:?}",
                s.verdict_of("o/r", 7)
            );
            assert!(refusal(&s, dv).is_some());
        }
    }

    /// #1265: the replacement of an author lead carries its work on, so its verdict is refused
    /// too: one written before the handoff was proved, a later one, one after the spawn records
    /// are gone, and its own replacement's.
    #[test]
    fn an_author_leads_replacement_cannot_approve_the_pr() {
        let (a, b, c) = ("agent:h/s/lead", "agent:h/s/lead-2", "agent:h/s/lead-3");
        for ready_last in [false, true] {
            let mut s = leads();
            for next in [b, c] {
                s.apply(&role_led(next, Level::DomainLead, Some("agent:h/s/root")));
            }
            let mut ready = ready_by(a, "o/r", 7, PR_SHA);
            ready.ts -= chrono::Duration::seconds(30);
            s.apply(&prior_spawn_req_ev(a));
            s.apply(&agent_up(a));
            if !ready_last {
                s.apply(&ready);
                assert_eq!(refusal(&s, b), None, "no handoff yet");
                s.apply(&verdict_by(b, crate::event::Verdict::Ready, PR_SHA));
            }
            for (old, new) in [(a, b), (b, c)] {
                let [req, result] = spawned("agent:h/s/root", new, Some(old));
                for e in [req, agent_up(new), result] {
                    s.apply(&e);
                }
            }
            if ready_last {
                s.apply(&ready);
            } else {
                assert!(
                    matches!(
                        s.verdict_of("o/r", 7),
                        Some(crate::pr_lifecycle::VerdictState::Refused { by, .. }) if by == b
                    ),
                    "{:?}",
                    s.verdict_of("o/r", 7)
                );
            }
            s.spawns.clear();
            for who in [a, b, c] {
                let why = refusal(&s, who).unwrap_or_else(|| panic!("{who} may approve"));
                assert!(why.contains("o/r#7's author"), "{why}");
            }
            assert_eq!(refusal(&s, "agent:h/s/other"), None);
        }
    }

    /// #1265: with no READY tell nobody is known to have written the PR, so a lead's or the
    /// root's rank does not count; the refusal names both commands, and each opens the way.
    #[test]
    fn a_pr_nobody_announced_takes_only_its_reviewers_verdict_and_says_how() {
        let mut s = leads();
        for who in ["agent:h/s/lead", "agent:h/s/root"] {
            let why = refusal(&s, who).expect("no author is known");
            for part in [
                "no known author",
                "`agent-fleet spawn o/r --reviews o/r#7`",
                "`agent-fleet reviewer o/r#7 <agent>`",
            ] {
                assert!(why.contains(part), "{part}: {why}");
            }
        }
        // Named by a lead: a plain agent, or another lead. Nobody names itself.
        let mut named = s.clone();
        named.apply(&naming("agent:h/s/lead", "agent:h/s/lead"));
        assert!(refusal(&named, "agent:h/s/lead").is_some());
        for reviewer in ["agent:h/s/v", "agent:h/s/other"] {
            named.apply(&naming("agent:h/s/lead", reviewer));
            assert_eq!(refusal(&named, reviewer), None);
            assert!(refusal(&named, "agent:h/s/lead").is_some());
        }
        // Spawned for it with the reviewer profile; its own READY tell makes it no author.
        for e in spawned("agent:h/s/other", "agent:h/s/v-7", None) {
            s.apply(&e);
        }
        assert_eq!(refusal(&s, "agent:h/s/v-7"), None);
        s.apply(&ready_by("agent:h/s/v-7", "o/r", 7, PR_SHA));
        assert_eq!(refusal(&s, "agent:h/s/v-7"), None);
        assert!(refusal(&s, "agent:h/s/lead").is_some());
    }

    /// #1265: a reviewer whose READY tell binds it as the implementer loses the verdict it gave
    /// before: the refusal is of the writer, not of the PR.
    #[test]
    fn a_ready_verdict_falls_when_its_writer_binds_as_the_implementer() {
        use crate::pr_lifecycle::VerdictState;
        let v = "agent:h/s/v";
        let mut s = leads();
        s.apply(&naming("agent:h/s/root", v));
        s.apply(&verdict_by(v, crate::event::Verdict::Ready, PR_SHA));
        assert!(
            matches!(s.verdict_of("o/r", 7), Some(VerdictState::Ready { by, .. }) if by == v),
            "{:?}",
            s.verdict_of("o/r", 7)
        );
        // Another worker's binding leaves it alone.
        let mut other = s.clone();
        other.apply(&ready_by("agent:h/s/dv", "o/r", 7, PR_SHA));
        assert!(matches!(
            other.verdict_of("o/r", 7),
            Some(VerdictState::Ready { .. })
        ));
        s.apply(&ready_by(v, "o/r", 7, PR_SHA));
        assert_eq!(s.implementer_of("o/r", 7), Some(v));
        assert!(
            matches!(
                s.verdict_of("o/r", 7),
                Some(VerdictState::Refused { by, why, .. })
                    if by == v && why.contains("is o/r#7's implementer")
            ),
            "{:?}",
            s.verdict_of("o/r", 7)
        );
    }

    /// A state from before `lead_authors` loads, and one with it keeps it.
    #[test]
    fn an_open_pr_from_before_the_lead_authors_loads() {
        let mut s = leads();
        s.apply(&ready_by("agent:h/s/lead", "o/r", 7, PR_SHA));
        let mut v = serde_json::to_value(&s).unwrap();
        let again: State = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(again.prs, s.prs);
        let text = v["prs"].to_string();
        assert!(text.contains("lead_authors"), "{text}");
        let text = text.replace("\"lead_authors\":[\"agent:h/s/lead\"],", "");
        assert!(!text.contains("lead_authors"), "{text}");
        v["prs"] = serde_json::from_str(&text).unwrap();
        let old: State = serde_json::from_value(v).unwrap();
        assert!(
            old.open_pr("o/r", 7)
                .is_some_and(|o| o.lead_authors.is_empty())
        );
    }

    /// #1265: a lead or the root names the reviewer, logged; its verdict counts at this head
    /// and later ones. Nobody below lead can name one, and the author never is one.
    #[test]
    fn a_reviewer_named_by_a_lead_or_root_counts_at_every_later_head() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let later = "fedcba9876543210fedcba9876543210fedcba98";
        let mut s = State::default();
        s.apply(&role("agent:h/s/root", Level::RootCoordinator));
        s.apply(&role_led(
            "agent:h/s/x",
            Level::Implementer,
            Some("agent:h/s/root"),
        ));
        s.apply(&ready_by("agent:h/s/x", "o/r", 7, sha));
        let name = |by: &str, reviewer: &str| {
            let mut e = ev(
                ActorKind::Agent,
                Known::ReviewerNamed(crate::event::ReviewerNamed {
                    repo: "O/R".into(),
                    pr: 7,
                    reviewer: reviewer.into(),
                }),
            );
            e.actor.id = by.into();
            e.into_event()
        };
        let named = |s: &State| {
            s.open_pr("o/r", 7)
                .and_then(|o| o.named_reviewer.as_ref())
                .map(|n| n.reviewer.clone())
        };
        let counts = |s: &State, who: &str, at: &str| {
            s.verdict_refused(who, &ready_verdict(at), Utc::now())
                .is_none()
        };
        // An implementer cannot name one; the root cannot name the author.
        s.apply(&name("agent:h/s/x", "agent:h/s/pal"));
        s.apply(&name("agent:h/s/root", "agent:h/s/x"));
        assert_eq!(named(&s), None);
        assert!(!counts(&s, "agent:h/s/pal", sha));
        // The refusal names the command that fixes it (#1268), but not to the author.
        let why = |who: &str| s.verdict_refused(who, &ready_verdict(sha), Utc::now());
        assert!(
            why("agent:h/s/v")
                .is_some_and(|w| w.contains("`agent-fleet reviewer o/r#7 agent:h/s/v`"))
        );
        assert!(why("agent:h/s/x").is_some_and(|w| !w.contains("agent-fleet reviewer")));
        s.apply(&name("agent:h/s/root", "agent:h/s/v"));
        assert_eq!(named(&s).as_deref(), Some("agent:h/s/v"));
        assert!(counts(&s, "agent:h/s/v", sha));
        // A new head: the naming holds.
        s.apply(&ready_by("agent:h/s/x", "o/r", 7, later));
        assert!(counts(&s, "agent:h/s/v", later));
        // The author's own verdict is still refused.
        assert!(!counts(&s, "agent:h/s/x", later));
    }

    /// #1268: the named reviewer's READY replaces its own and anyone's older CHANGES at that sha;
    /// one written before the naming, another agent's or the author's does not.
    #[test]
    fn a_named_reviewers_ready_replaces_an_older_changes() {
        use crate::event::Verdict::{Changes, Ready};
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let t0 = Utc::now();
        let at = |mut e: Event, secs: i64| {
            e.ts = t0 + chrono::Duration::seconds(secs);
            e
        };
        let mut named = ev(
            ActorKind::Agent,
            Known::ReviewerNamed(crate::event::ReviewerNamed {
                repo: "o/r".into(),
                pr: 7,
                reviewer: "agent:h/s/v".into(),
            }),
        );
        named.actor.id = "agent:h/s/root".into();
        let named = at(named.into_event(), 20);
        let after = |vetoed_by: &str, by: &str, secs: i64| {
            let mut s = State::default();
            s.apply(&role("agent:h/s/root", Level::RootCoordinator));
            s.apply(&at(ready_by("agent:h/s/x", "o/r", 7, sha), 0));
            s.apply(&at(verdict_by(vetoed_by, Changes, sha), 5));
            s.apply(&named);
            s.apply(&at(verdict_by(by, Ready, sha), secs));
            s
        };
        let ready_after = |vetoed_by: &str, by: &str, secs: i64| {
            matches!(
                after(vetoed_by, by, secs).verdict_of("o/r", 7),
                Some(crate::pr_lifecycle::VerdictState::Ready { by: kept, .. }) if kept == by
            )
        };
        assert!(ready_after("agent:h/s/v", "agent:h/s/v", 30), "its own");
        assert!(ready_after("agent:h/s/old", "agent:h/s/v", 30), "another's");
        assert!(!ready_after("agent:h/s/old", "agent:h/s/v", 10), "unnamed");
        assert!(!ready_after("agent:h/s/old", "agent:h/s/w", 30));
        assert!(!ready_after("agent:h/s/old", "agent:h/s/x", 30), "author");
        // A CHANGES written after that READY blocks again, whoever writes it.
        let mut s = after("agent:h/s/old", "agent:h/s/v", 30);
        s.apply(&at(verdict_by("agent:h/s/old", Changes, sha), 40));
        assert!(matches!(
            s.verdict_of("o/r", 7),
            Some(crate::pr_lifecycle::VerdictState::Changes { by, .. }) if by == "agent:h/s/old"
        ));
    }

    /// #2839: a named reviewer that was started as one and owns no other task binds nothing by
    /// its READY. Anyone else named stays as before: its READY binds, and it cannot approve.
    #[test]
    fn a_named_reviewers_ready_binds_nothing() {
        const ROOT: &str = "agent:h/s/root";
        const V: &str = "agent:h/s/v";
        const X: &str = "agent:h/s/x";
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let naming = || {
            let mut e = ev(
                ActorKind::Agent,
                Known::ReviewerNamed(crate::event::ReviewerNamed {
                    repo: "o/r".into(),
                    pr: 7,
                    reviewer: V.into(),
                }),
            );
            e.actor.id = ROOT.into();
            e.into_event()
        };
        let spawn = |profile: &str| {
            let request: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
                "name": "v", "agent": V, "host": "h", "session": "s", "repo": "o/r",
                "branch": "v", "profile": profile, "brief": "", "why": "asked"
            }))
            .unwrap();
            let mut e = ev(ActorKind::Agent, Known::SpawnRequested(Box::new(request)));
            e.actor.id = ROOT.into();
            e.into_event()
        };
        let other_task = || {
            let assigned = Known::TaskAssigned(crate::event::TaskAssigned {
                expect: None,
                agent: V.into(),
                lead: None,
            });
            ev(ActorKind::Agent, assigned).task("task:r/9").into_event()
        };
        let start = |events: Vec<Event>| {
            let mut s = State::default();
            // The events above are made before this one, and it must be the older.
            let mut root = role(ROOT, Level::RootCoordinator);
            root.ts -= chrono::Duration::hours(1);
            s.apply(&root);
            for e in events {
                s.apply(&e);
            }
            s
        };
        let implementer = |s: &State| s.implementer_of("o/r", 7).map(str::to_string);
        let refused = |s: &State| {
            s.verdict_refused(V, &ready_verdict(sha), Utc::now())
                .is_some()
        };
        let ready = |who: &str| ready_by(who, "o/r", 7, sha);

        let mut s = start(vec![spawn("reviewer"), naming(), ready(V)]);
        assert_eq!(implementer(&s), None);
        assert!(refused(&s), "it alone said READY: it may be the author");
        let note = s.ready_note("o/r", 7, V, Utc::now()).expect("told");
        assert!(note.contains("`agent-fleet verdict o/r#7"), "{note}");
        s.apply(&ready(X));
        assert_eq!(implementer(&s).as_deref(), Some(X));
        assert!(!refused(&s));

        let s = start(vec![spawn("reviewer"), naming(), ready(X), ready(V)]);
        assert_eq!(implementer(&s).as_deref(), Some(X));
        assert!(
            !refused(&s),
            "bound first: its post and verdict still count"
        );

        // No spawn of a reviewer, or work of its own: the READY stands as it did.
        for events in [
            vec![naming(), ready(V)],
            vec![spawn("sonnet"), naming(), ready(V)],
            vec![spawn("reviewer"), other_task(), naming(), ready(V)],
        ] {
            let mut s = start(events);
            assert_eq!(implementer(&s).as_deref(), Some(V));
            s.apply(&ready(X));
            assert!(refused(&s), "the author, named, cannot approve");
        }
    }

    /// #1493, step by step: A's review and CHANGES, the author's READY again at that sha, B
    /// named, B's review and READY. A is not up. A naming or a post in another order, or by
    /// another, leaves A's review standing.
    #[test]
    fn a_reviewer_named_after_a_changes_replaces_it_at_that_sha() {
        use crate::event::Verdict::{Changes, Ready};
        use crate::pr_lifecycle::ReviewState;
        const ROOT: &str = "agent:h/s/root";
        const A: &str = "agent:h/s/a";
        const B: &str = "agent:h/s/b";
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let t0 = Utc::now();
        let at = |mut e: Event, secs: i64| {
            e.ts = t0 + chrono::Duration::seconds(secs);
            e
        };
        let naming = |reviewer: &str| {
            let mut e = ev(
                ActorKind::Agent,
                Known::ReviewerNamed(crate::event::ReviewerNamed {
                    repo: "o/r".into(),
                    pr: 7,
                    reviewer: reviewer.into(),
                }),
            );
            e.actor.id = ROOT.into();
            e.into_event()
        };
        let post = |by: &str, findings: u64| {
            let mut e = ev(
                ActorKind::Agent,
                Known::ReviewPosted(ReviewPosted {
                    repo: "o/r".into(),
                    pr: 7,
                    sha: sha.into(),
                    findings,
                }),
            );
            e.actor.id = by.into();
            e.into_event()
        };
        // A as the host started it for the READY, under the name its spawn gives it.
        let why = format!(
            "agent:h/s/x READY o/r#7 at {}; profile p has review = \"r\"",
            &sha[..8]
        );
        let request: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": A, "host": "h", "session": "s", "repo": "o/r",
            "branch": "a", "profile": "r", "brief": "", "why": why
        }))
        .unwrap();
        let mut spawn = ev(ActorKind::Host, Known::SpawnRequested(Box::new(request)));
        spawn.actor.id = "host:h".into();
        let spawn = spawn.into_event();
        let spawned = from(
            "host:h",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: A.into(),
                ok: true,
                pane: None,
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&spawn.id)
        .into_event();
        // A is host-spawned or named. B is named (at 20 after A's review, at 3 before it), and
        // someone posts.
        let after = |hosted: bool, named: &str, named_at: i64, poster: &str, posted_at: i64| {
            let mut s = State::default();
            s.apply(&at(role(ROOT, Level::RootCoordinator), 0));
            s.apply(&at(ready_by("agent:h/s/x", "o/r", 7, sha), 1));
            if hosted {
                s.apply(&at(spawn.clone(), 2));
                s.apply(&at(spawned.clone(), 3));
            } else {
                s.apply(&at(naming(A), 2));
            }
            s.apply(&at(post(A, 1), 4));
            s.apply(&at(verdict_by(A, Changes, sha), 5));
            s.apply(&at(ready_by("agent:h/s/x", "o/r", 7, sha), 10));
            s.apply(&at(naming(named), named_at));
            s.apply(&at(post(poster, 0), posted_at));
            s
        };
        let reviewed_by = |s: &State| match &s.open_pr("o/r", 7).expect("open").review {
            ReviewState::Reviewed { by, .. } => by.clone(),
            other => panic!("{other:?}"),
        };
        for hosted in [false, true] {
            let mut s = after(hosted, B, 20, B, 25);
            assert_eq!(reviewed_by(&s), B);
            s.apply(&at(verdict_by(B, Ready, sha), 30));
            let kept = s.verdict_of("o/r", 7);
            assert!(
                matches!(
                    kept,
                    Some(crate::pr_lifecycle::VerdictState::Ready { by, .. }) if by == B
                ),
                "{kept:?}"
            );
            // The author's next READY at that sha keeps B's review.
            s.apply(&at(ready_by("agent:h/s/x", "o/r", 7, sha), 40));
            assert_eq!(reviewed_by(&s), B);
            assert_eq!(
                reviewed_by(&after(hosted, B, 20, B, 15)),
                A,
                "posted before the naming"
            );
            assert_eq!(
                reviewed_by(&after(hosted, B, 3, B, 25)),
                A,
                "named before A's review"
            );
            assert_eq!(
                reviewed_by(&after(hosted, B, 20, "agent:h/s/c", 25)),
                A,
                "unnamed"
            );
            // By findings: A's first post found 1, its second 0 replaces nothing.
            let again = after(hosted, A, 20, A, 25);
            let kept = &again.open_pr("o/r", 7).expect("open").review;
            assert!(
                matches!(kept, ReviewState::Reviewed { by, findings: 1, .. } if by == A),
                "the same reviewer: {kept:?}"
            );
        }
    }

    /// #1268: a naming counts for a verdict written after it, in whichever order the two fold; a
    /// naming made after the verdict does not make that verdict count.
    #[test]
    fn a_naming_counts_only_for_a_verdict_written_after_it() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let t0 = Utc::now();
        let mut s = State::default();
        s.apply(&role("agent:h/s/root", Level::RootCoordinator));
        s.apply(&ready_by("agent:h/s/x", "o/r", 7, sha));
        let mut verdict = verdict_by("agent:h/s/v", crate::event::Verdict::Ready, sha);
        verdict.ts = t0 + chrono::Duration::seconds(10);
        s.apply(&verdict);
        let named_at = |secs: i64| {
            let mut e = ev(
                ActorKind::Agent,
                Known::ReviewerNamed(crate::event::ReviewerNamed {
                    repo: "o/r".into(),
                    pr: 7,
                    reviewer: "agent:h/s/v".into(),
                }),
            );
            e.actor.id = "agent:h/s/root".into();
            e.ts = t0 + chrono::Duration::seconds(secs);
            e.into_event()
        };
        let ready = |s: &State| {
            matches!(
                s.verdict_of("o/r", 7),
                Some(crate::pr_lifecycle::VerdictState::Ready { .. })
            )
        };
        assert!(!ready(&s));
        let mut after = s.clone();
        after.apply(&named_at(20));
        assert!(!ready(&after));
        s.apply(&named_at(5));
        assert!(ready(&s));
    }

    /// #1377: every order of two writers' CHANGES and a third's READY at one sha, and a new head.
    #[test]
    fn a_leads_changes_falls_only_to_that_lead_or_the_root() {
        use crate::event::Verdict::{self, Changes, Ready};
        const ROOT: &str = "agent:h/s/root";
        const UPPER: &str = "agent:h/s/upper";
        const LEAD: &str = "agent:h/s/lead";
        const READER: &str = "agent:h/s/reader";
        const AUTHOR: &str = "agent:h/s/x";
        const OTHER: &str = "agent:h/s/other";
        const ALL: [&str; 6] = [ROOT, UPPER, LEAD, READER, AUTHOR, OTHER];
        // Whose CHANGES, and whose READY removes it. The author's and the other agent's own
        // READY is refused, so it removes nothing.
        let lifts: BTreeMap<&str, [&str; 2]> = [
            (ROOT, [ROOT, ROOT]),
            (UPPER, [ROOT, UPPER]),
            (LEAD, [ROOT, LEAD]),
            (READER, [ROOT, READER]),
            (AUTHOR, [ROOT, READER]),
            (OTHER, [ROOT, READER]),
        ]
        .into();
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let later = "89abcdef0123456789abcdef0123456789abcdef";
        let t0 = Utc::now();
        let at = |mut e: Event, secs: i64| {
            e.ts = t0 + chrono::Duration::seconds(secs);
            e
        };
        let folded = |verdicts: &[(&str, Verdict)]| {
            let mut s = State::default();
            s.apply(&at(role(ROOT, Level::RootCoordinator), 0));
            s.apply(&at(role_led(UPPER, Level::DomainLead, Some(ROOT)), 0));
            s.apply(&at(
                role_led(LEAD, Level::ImplementationLead, Some(UPPER)),
                0,
            ));
            s.apply(&at(role_led(AUTHOR, Level::Implementer, Some(LEAD)), 0));
            s.apply(&at(ready_by(AUTHOR, "o/r", 7, sha), 1));
            let mut named = ev(
                ActorKind::Agent,
                Known::ReviewerNamed(crate::event::ReviewerNamed {
                    repo: "o/r".into(),
                    pr: 7,
                    reviewer: READER.into(),
                }),
            );
            named.actor.id = ROOT.into();
            s.apply(&at(named.into_event(), 2));
            for (i, (by, v)) in verdicts.iter().enumerate() {
                s.apply(&at(verdict_by(by, *v, sha), 10 + i as i64));
            }
            s
        };
        let open_changes = |s: &State| -> std::collections::BTreeSet<String> {
            let open = s.open_pr("o/r", 7).expect("open");
            open.open_changes()
                .into_iter()
                .map(|(by, _)| by.to_string())
                .collect()
        };
        for first in ALL {
            for second in ALL {
                for reader in ALL {
                    let s = folded(&[(first, Changes), (second, Changes), (reader, Ready)]);
                    let left: std::collections::BTreeSet<String> = [first, second]
                        .into_iter()
                        .filter(|c| !lifts[c].contains(&reader))
                        .map(str::to_string)
                        .collect();
                    let order = format!("{first} CHANGES, {second} CHANGES, {reader} READY");
                    assert_eq!(open_changes(&s), left, "{order}");
                    let kept = kept_verdict(&s);
                    if left.is_empty() {
                        assert_eq!((kept.verdict, kept.by.as_str()), (Ready, reader), "{order}");
                    } else {
                        assert_eq!(kept.verdict, Changes, "{order}");
                    }
                }
            }
            // A new head clears them all.
            let mut s = folded(&[(first, Changes), (LEAD, Changes)]);
            s.apply(&at(ready_by(AUTHOR, "o/r", 7, later), 20));
            s.apply(&at(verdict_by(READER, Ready, later), 21));
            assert_eq!(kept_verdict(&s).verdict, Ready, "{first}, new head");
            assert!(open_changes(&s).is_empty(), "{first}, new head");
        }
        let kept = |verdicts: &[(&str, Verdict)]| {
            let v = kept_verdict(&folded(verdicts));
            (v.verdict, v.by)
        };
        // The issue's three cases.
        assert_eq!(
            kept(&[(LEAD, Changes), (READER, Ready)]),
            (Changes, LEAD.to_string())
        );
        assert_eq!(
            kept(&[(LEAD, Changes), (LEAD, Ready), (READER, Ready)]),
            (Ready, READER.to_string())
        );
        assert_eq!(
            kept(&[(READER, Changes), (READER, Ready)]),
            (Ready, READER.to_string())
        );
        // The review's two: the lead's READY leaves the reader's CHANGES, and a lead above
        // does not lift the lead's.
        assert_eq!(
            kept(&[(LEAD, Changes), (READER, Changes), (LEAD, Ready)]),
            (Changes, READER.to_string())
        );
        assert_eq!(
            kept(&[(LEAD, Changes), (UPPER, Changes), (UPPER, Ready)]),
            (Changes, LEAD.to_string())
        );
    }

    /// A state from before `other_changes` loads, and one with it keeps it.
    #[test]
    fn an_open_pr_from_before_the_other_changes_loads() {
        let mut s = leads();
        for by in ["agent:h/s/a", "agent:h/s/b"] {
            s.apply(&verdict_by(by, crate::event::Verdict::Changes, PR_SHA));
        }
        let mut v = serde_json::to_value(&s).unwrap();
        let again: State = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(again.prs, s.prs);
        let open = v["prs"]["o/r#7"]["open"]
            .as_object_mut()
            .expect("the open PR");
        assert!(open.remove("other_changes").is_some(), "{open:?}");
        let old: State = serde_json::from_value(v).unwrap();
        assert!(
            old.open_pr("o/r", 7)
                .is_some_and(|o| o.other_changes.is_empty())
        );
    }

    /// #1386: a posted review settles its sha while its writer is up or its verdict stands.
    #[test]
    fn a_posted_review_settles_while_its_writer_is_up_or_has_judged() {
        use crate::pr_lifecycle::ReviewState;
        const V: &str = "agent:h/s/v";
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let after = |up: bool, judged: bool| {
            let mut s = State::default();
            s.apply(&role("agent:h/s/root", Level::RootCoordinator));
            s.apply(&ready_by("agent:h/s/x", "o/r", 7, sha));
            if up {
                let v = AgentUp {
                    agent: V.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Idle,
                    pane: None,
                };
                s.apply(&ev(ActorKind::Host, Known::AgentUp(v)).into_event());
            }
            let mut named = ev(
                ActorKind::Agent,
                Known::ReviewerNamed(crate::event::ReviewerNamed {
                    repo: "o/r".into(),
                    pr: 7,
                    reviewer: V.into(),
                }),
            );
            named.actor.id = "agent:h/s/root".into();
            s.apply(&named.into_event());
            let mut post = ev(
                ActorKind::Agent,
                Known::ReviewPosted(ReviewPosted {
                    repo: "o/r".into(),
                    pr: 7,
                    sha: sha.into(),
                    findings: 0,
                }),
            );
            post.actor.id = V.into();
            s.apply(&post.into_event());
            if judged {
                s.apply(&verdict_by(V, crate::event::Verdict::Ready, sha));
            }
            s.apply(&ready_by("agent:h/s/x", "o/r", 7, sha));
            s.open_pr("o/r", 7).expect("open").review.clone()
        };
        for (up, judged) in [(true, false), (true, true), (false, true)] {
            let review = after(up, judged);
            assert!(
                matches!(review, ReviewState::Reviewed { .. }),
                "up {up}, judged {judged}: {review:?}"
            );
        }
        let review = after(false, false);
        assert!(matches!(review, ReviewState::Due { .. }), "{review:?}");
    }

    #[test]
    fn a_reviewer_a_lead_or_root_spawns_for_the_pr_at_its_sha_counts() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let mut s = State::default();
        s.apply(&role("agent:h/s/root", Level::RootCoordinator));
        s.apply(&role_led(
            "agent:h/s/x",
            Level::Implementer,
            Some("agent:h/s/root"),
        ));
        s.apply(&ready_by("agent:h/s/x", "o/r", 7, sha));
        let spawn = |by: &str, profile: &str, name: &str| {
            let request: SpawnRequested = serde_json::from_value(serde_json::json!({
                "name": name, "agent": format!("agent:h/s/{name}"), "host": "h",
                "session": "s", "repo": "o/r", "branch": name, "profile": profile,
                "brief": "x", "why": "Review PR #7 at 01234567"
            }))
            .unwrap();
            let mut e = ev(ActorKind::Agent, Known::SpawnRequested(Box::new(request)));
            e.actor.id = by.into();
            e.into_event()
        };
        // The implementer's own reviewer spawn, even once the host names x its lead, or a
        // root's spawn with another profile, makes no reviewer.
        s.apply(&spawn("agent:h/s/x", "reviewer", "v-x"));
        s.apply(&role_led(
            "agent:h/s/v-x",
            Level::Implementer,
            Some("agent:h/s/x"),
        ));
        s.apply(&spawn("agent:h/s/root", "opus", "v-o"));
        assert!(
            s.verdict_refused("agent:h/s/v-x", &ready_verdict(sha), Utc::now())
                .is_some()
        );
        let why = s
            .verdict_refused("agent:h/s/v-o", &ready_verdict(sha), Utc::now())
            .expect("a hand-spawned reviewer's verdict is refused");
        assert!(
            why.contains("the lifecycle names no reviewer at this sha"),
            "{why}"
        );
        assert!(
            why.contains("the lead or the root may give the verdict"),
            "{why}"
        );
        let req = spawn("agent:h/s/root", "reviewer", "v-7");
        let id = req.id.clone();
        s.apply(&req);
        // Not before the host answers it ok: a request it refused made no reviewer.
        assert!(
            s.verdict_refused("agent:h/s/v-7", &ready_verdict(sha), Utc::now())
                .is_some()
        );
        s.apply(
            &from(
                "host:h",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: "agent:h/s/v-7".into(),
                    ok: true,
                    pane: None,
                    worktree: None,
                    error: None,
                    model: None,
                }),
            )
            .re(&id)
            .into_event(),
        );
        assert_eq!(
            s.verdict_refused("agent:h/s/v-7", &ready_verdict(sha), Utc::now()),
            None
        );
        let why = s
            .verdict_refused("agent:h/s/rv-7", &ready_verdict(sha), Utc::now())
            .expect("another hand-spawned reviewer's verdict is refused");
        assert!(
            why.contains("the lifecycle names agent:h/s/v-7 as reviewer at this sha"),
            "{why}"
        );
        assert!(!why.contains("sha moved"), "{why}");
        let other = "fedcba9876543210fedcba9876543210fedcba98";
        let why = s
            .verdict_refused("agent:h/s/v-7", &ready_verdict(other), Utc::now())
            .expect("the same reviewer at another sha is refused");
        assert!(why.contains("the sha moved"), "{why}");
        assert!(why.contains(&sha[..8]), "{why}");
        assert!(!why.contains("not the reviewer"), "{why}");
    }

    /// The reviewer a host made for `o/r#123` is none for `o/r#12`, whose number starts the
    /// same, nor for a repository whose name ends the same, even at the same sha: its READY
    /// lifts no CHANGES there, and it may still write that PR.
    #[test]
    fn a_reviewer_of_another_pr_whose_name_contains_this_one_counts_for_nothing() {
        use crate::event::Verdict::{Changes, Ready};
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let v = "agent:h/s/v";
        let reviewed = |target: &str| {
            let mut s = State::default();
            let request: SpawnRequested = serde_json::from_value(serde_json::json!({
                "name": "v", "agent": v, "host": "h", "session": "s", "repo": "o/r",
                "branch": "v", "profile": "rv", "brief": "x",
                "why": format!("agent:h/s/w READY {target} at {sha}; profile p has review = \"rv\"")
            }))
            .unwrap();
            let req = from("host:h", Known::SpawnRequested(Box::new(request))).into_event();
            s.apply(&req);
            s.apply(&crate::state::tests::spawn_result_ev(&req, v, true, None));
            s.apply(&ready_by("agent:h/s/x", "o/r", 12, sha));
            s
        };
        let verdict = |by: &str, verdict| {
            let mut e = ev(
                ActorKind::Agent,
                Known::ReviewVerdict(ReviewVerdict {
                    repo: "o/r".into(),
                    pr: 12,
                    sha: sha.into(),
                    verdict,
                    at_head: None,
                }),
            );
            e.actor.id = by.into();
            e.into_event()
        };
        let lifted = |target: &str| {
            let mut s = reviewed(target);
            s.apply(&verdict("agent:h/s/other", Changes));
            s.apply(&verdict(v, Ready));
            matches!(
                s.verdict_of("o/r", 12),
                Some(crate::pr_lifecycle::VerdictState::Ready { .. })
            )
        };
        assert!(lifted("o/r#12"), "its own PR's reviewer lifts it");
        assert!(lifted("O/R#12"), "in any case");
        for other in ["o/r#123", "foo/r#12", "zo/r#12"] {
            assert!(!lifted(other), "{other}");
            let s = reviewed(other);
            assert!(s.reviewer_of("o/r", 12, v).is_none(), "{other}");
            assert!(s.implementer_candidate("o/r", 12, v), "{other}");
        }
    }

    /// #860: Due is evidence that no reviewer exists yet, not evidence that one is reviewing
    /// the READY's sha. A verdict at another sha must not be misdiagnosed as a sha move.
    #[test]
    fn a_verdict_at_another_sha_while_review_is_due_is_not_a_sha_move() {
        let ready_sha = "0123456789abcdef0123456789abcdef01234567";
        let head_sha = "fedcba9876543210fedcba9876543210fedcba98";
        let mut s = State::default();
        s.apply(&role_led(
            "agent:h/s/x",
            Level::Implementer,
            Some("agent:h/s/root"),
        ));
        s.apply(&ready_by("agent:h/s/x", "o/r", 7, ready_sha));
        let why = s
            .verdict_refused("agent:h/s/rv-7", &ready_verdict(head_sha), Utc::now())
            .expect("a hand-spawned reviewer's verdict is refused");
        assert!(
            why.contains("the lifecycle names no reviewer at this sha"),
            "{why}"
        );
        assert!(!why.contains("sha moved"), "{why}");
    }

    #[test]
    fn a_verdict_folds_only_from_a_reviewer_lead_or_root_never_the_implementer() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let t0 = Utc::now();
        let mut s = State::default();
        let up = |s: &mut State, id: &str| {
            s.agents.insert(
                id.into(),
                Agent {
                    bg_job: false,
                    life: String::new(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state: AgentState::Idle,
                    since: t0,
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: None,
                },
            );
        };
        for id in ["agent:h/s/dv-7", "agent:h/s/x", "agent:h/s/lead"] {
            up(&mut s, id);
        }
        s.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, sha));
        // The implementer's own verdict for the same sha is refused, naming the writer.
        s.apply(&verdict_by(
            "agent:h/s/dv-7",
            crate::event::Verdict::Ready,
            sha,
        ));
        let v = kept_verdict(&s);
        assert_eq!(v.by, "agent:h/s/dv-7");
        assert_eq!(
            v.refused.as_deref(),
            Some(
                "agent:h/s/dv-7 is o/r#7's implementer; the lead or the root may give the verdict"
            )
        );
        // So is any other agent that is no reviewer, lead or root.
        s.apply(&verdict_by(
            "agent:h/s/x",
            crate::event::Verdict::Ready,
            sha,
        ));
        let v = kept_verdict(&s);
        assert_eq!(v.by, "agent:h/s/x");
        assert!(
            v.refused
                .as_deref()
                .is_some_and(|r| r.contains("no reviewer, lead or root")),
            "{v:?}"
        );
        // A lead's verdict for the same sha is kept.
        s.apply(&role("agent:h/s/lead", Level::DomainLead));
        s.apply(&verdict_by(
            "agent:h/s/lead",
            crate::event::Verdict::Ready,
            sha,
        ));
        let v = kept_verdict(&s);
        assert_eq!((&v.by, &v.refused), (&"agent:h/s/lead".to_string(), &None));
        // A refused verdict cannot displace the accepted one, even a newer try.
        s.apply(&verdict_by(
            "agent:h/s/dv-7",
            crate::event::Verdict::Ready,
            sha,
        ));
        assert_eq!(kept_verdict(&s).by, "agent:h/s/lead");
        // A repo slug is case-insensitive: a verdict written `O/R#7` is the one `o/r#7` reads.
        s.apply(&verdict_at(
            "agent:h/s/lead",
            "O/R",
            crate::event::Verdict::Ready,
            sha,
        ));
        assert!(!s.prs.contains_key("O/R#7"));
        assert_eq!(kept_verdict(&s).by, "agent:h/s/lead");
        // A lead's READY-shaped tell announces a verdict, it does not claim the PR's work:
        // the binding is first-worker-wins, so dv-7 stays the implementer.
        s.apply(&ready_by("agent:h/s/lead", "o/r", 7, sha));
        s.apply(&ready_by("agent:h/s/x", "o/r", 7, sha));
        assert_eq!(s.implementer_of("o/r", 7), Some("agent:h/s/dv-7"));
        // A CHANGES is a veto anyone may write — even the implementer's lands.
        s.apply(&verdict_by(
            "agent:h/s/dv-7",
            crate::event::Verdict::Changes,
            sha,
        ));
        let v = kept_verdict(&s);
        assert_eq!(
            (&v.by, &v.verdict, &v.refused),
            (
                &"agent:h/s/dv-7".to_string(),
                &crate::event::Verdict::Changes,
                &None
            )
        );
        // Even when a spawn names the implementer itself the reviewer — a degenerate
        // self-review — the implementer check decides first, so the verdict is refused.
        let mut s = State::default();
        up(&mut s, "agent:h/s/dv-7");
        s.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, sha));
        let name = format!("s-rv7x-{}", &sha[..8]);
        let mut sp = ev(
            ActorKind::Host,
            Known::SpawnRequested(Box::new(SpawnRequested {
                class: None,
                estimate: None,
                role: None,
                name: name.clone(),
                agent: "agent:h/s/dv-7".into(),
                host: "h".into(),
                session: "s".into(),
                repo: "o/r".into(),
                issue: None,
                branch: name,
                profile: "sonnet".into(),
                brief: String::new(),
                level: None,
                lead: None,
                worktree: None,
                in_place: false,
                replaces: None,
                handoff: None,
                takes_name: None,
                expect: None,
                mcp: Vec::new(),
                needs: None,
                why: format!(
                    "agent:h/s/dv-7 READY o/r#7 at {}; profile devin has review = \"sonnet\"",
                    &sha[..8]
                ),
            })),
        );
        sp.actor.id = "host:h".into();
        s.apply(&sp.into_event());
        s.apply(&verdict_by(
            "agent:h/s/dv-7",
            crate::event::Verdict::Ready,
            sha,
        ));
        let v = kept_verdict(&s);
        assert_eq!(
            v.refused.as_deref(),
            Some(
                "agent:h/s/dv-7 is o/r#7's implementer; the lead or the root may give the verdict"
            )
        );
        // The reviewer a host spawned for the PR at that sha counts too.
        let mut s = State::default();
        up(&mut s, "agent:h/s/dv-7");
        s.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, sha));
        let name = format!("s-rv7-{}", &sha[..8]);
        let mut sp = ev(
            ActorKind::Host,
            Known::SpawnRequested(Box::new(SpawnRequested {
                class: None,
                estimate: None,
                role: None,
                name: name.clone(),
                agent: format!("agent:h/s/{name}"),
                host: "h".into(),
                session: "s".into(),
                repo: "o/r".into(),
                issue: None,
                branch: name,
                profile: "sonnet".into(),
                brief: String::new(),
                level: None,
                lead: None,
                worktree: None,
                in_place: false,
                replaces: None,
                handoff: None,
                takes_name: None,
                expect: None,
                mcp: Vec::new(),
                needs: None,
                why: format!(
                    "agent:h/s/dv-7 READY o/r#7 at {}; profile devin has review = \"sonnet\"",
                    &sha[..8]
                ),
            })),
        );
        sp.actor.id = "host:h".into();
        let sp = sp.into_event();
        let spawn_id = sp.id.clone();
        s.apply(&sp);
        let reviewer = format!("agent:h/s/s-rv7-{}", &sha[..8]);
        s.apply(
            &from(
                "host:h",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: reviewer.clone(),
                    ok: true,
                    pane: None,
                    worktree: None,
                    error: None,
                    model: None,
                }),
            )
            .re(&spawn_id)
            .into_event(),
        );
        s.apply(&verdict_by(&reviewer, crate::event::Verdict::Ready, sha));
        let v = kept_verdict(&s);
        assert_eq!((&v.by, &v.refused), (&reviewer, &None));
    }

    #[test]
    fn a_verdict_refused_before_its_reviewer_spawn_is_rejudged_when_the_spawn_lands() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let mut s = State::default();
        s.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, sha));
        let name = format!("s-rv7-{}", &sha[..8]);
        let reviewer = format!("agent:h/s/{name}");
        // Replica order can put the verdict before the reviewer spawn evidence it followed.
        let verdict = verdict_by(&reviewer, crate::event::Verdict::Ready, sha);
        let written = verdict.ts;
        s.apply(&verdict);
        assert!(kept_verdict(&s).refused.is_some());
        let mut sp = ev(
            ActorKind::Host,
            Known::SpawnRequested(Box::new(SpawnRequested {
                class: None,
                estimate: None,
                role: None,
                name: name.clone(),
                agent: reviewer.clone(),
                host: "h".into(),
                session: "s".into(),
                repo: "o/r".into(),
                issue: None,
                branch: name,
                profile: "sonnet".into(),
                brief: String::new(),
                level: None,
                lead: None,
                worktree: None,
                in_place: false,
                replaces: None,
                handoff: None,
                takes_name: None,
                expect: None,
                mcp: Vec::new(),
                needs: None,
                why: format!(
                    "agent:h/s/dv-7 READY o/r#7 at {sha}; profile devin has review = \"sonnet\""
                ),
            })),
        );
        sp.actor.id = "host:h".into();
        let mut sp = sp.into_event();
        let spawn_id = sp.id.clone();
        sp.ts = written - chrono::Duration::milliseconds(2);
        s.apply(&sp);
        assert!(
            kept_verdict(&s).refused.is_some(),
            "the request alone has not spawned the reviewer"
        );
        let mut result = from(
            "host:h",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: reviewer.clone(),
                ok: true,
                pane: None,
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&spawn_id)
        .into_event();
        result.ts = written - chrono::Duration::milliseconds(1);
        s.apply(&result);
        let v = kept_verdict(&s);
        assert_eq!((&v.by, &v.refused), (&reviewer, &None));
    }

    /// #1129: a host restart spools the reviewer's `spawn.result`, so it folds after the verdict.
    /// The refusal says which proof is missing and never names the writer as the reviewer; the
    /// result, once folded with a stamp before the verdict, accepts it.
    #[test]
    fn a_refused_reviewer_is_told_which_spawn_proof_is_missing() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let (mut s, reviewer, _, spawn_id) = requested_review();
        let verdict = verdict_by(&reviewer, crate::event::Verdict::Ready, sha);
        let written = verdict.ts;
        s.apply(&verdict);
        let why = kept_verdict(&s).refused.expect("no ok result yet");
        assert!(why.contains("has no ok result yet"), "{why}");
        assert!(!why.contains("as reviewer at this sha"), "{why}");
        let result = |ok: bool, ts| {
            let mut e = from(
                "host:h",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: reviewer.clone(),
                    ok,
                    pane: None,
                    worktree: None,
                    error: (!ok).then(|| "no pane".into()),
                    model: None,
                }),
            )
            .re(&spawn_id)
            .into_event();
            e.ts = ts;
            e
        };
        // Failed results never prove it.
        let mut failed = s.clone();
        failed.apply(&result(false, written - chrono::Duration::seconds(1)));
        assert!(kept_verdict(&failed).refused.is_some());
        // An ok result stamped after a verdict is not proof for it, and the refusal says so.
        let (mut late, _, _, late_spawn) = requested_review();
        let mut after = result(true, written + chrono::Duration::seconds(5));
        after.re = Some(late_spawn);
        late.apply(&after);
        late.apply(&verdict);
        let why = kept_verdict(&late).refused.expect("stamped after");
        assert!(why.contains("answered ok after this verdict"), "{why}");
        // Folded late but stamped before: accepted.
        s.apply(&result(true, written - chrono::Duration::seconds(1)));
        let v = kept_verdict(&s);
        assert_eq!((&v.by, &v.refused), (&reviewer, &None));
    }

    /// #1129: spawn requested, the host restarts and its `agent.up` folds, the reviewer's verdict
    /// folds, and only then the spooled `spawn.result`. Up alone (the name in the lifecycle) is
    /// never proof: the verdict is refused naming the missing result until an ok one folds with
    /// a stamp before the verdict; a failed one never accepts it.
    #[test]
    fn a_spooled_spawn_result_after_agent_up_accepts_the_reviewers_verdict() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let (mut s, reviewer, _, spawn_id) = requested_review();
        let mut failed_path = s.clone();
        let up = from(
            "host:h",
            Known::AgentUp(AgentUp {
                agent: reviewer.clone(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Working,
            }),
        )
        .into_event();
        s.apply(&up);
        failed_path.apply(&up);
        let verdict = verdict_by(&reviewer, crate::event::Verdict::Ready, sha);
        let written = verdict.ts;
        s.apply(&verdict);
        failed_path.apply(&verdict);
        let why = kept_verdict(&s).refused.expect("no result folded yet");
        assert!(why.contains("has no ok result yet"), "{why}");
        let result = |ok: bool| {
            let mut e = from(
                "host:h",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: reviewer.clone(),
                    ok,
                    pane: None,
                    worktree: None,
                    error: (!ok).then(|| "no pane".into()),
                    model: None,
                }),
            )
            .re(&spawn_id)
            .into_event();
            e.ts = written - chrono::Duration::seconds(1);
            e
        };
        failed_path.apply(&result(false));
        assert!(kept_verdict(&failed_path).refused.is_some());
        s.apply(&result(true));
        let v = kept_verdict(&s);
        assert_eq!((&v.by, &v.refused), (&reviewer, &None));
    }

    #[test]
    fn a_failed_reviewer_spawns_name_does_not_authorize_a_verdict() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let (mut s, reviewer, _, spawn_id) = requested_review();
        s.apply(
            &from(
                "host:h",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: reviewer.clone(),
                    ok: false,
                    pane: None,
                    worktree: None,
                    error: Some("no pane".into()),
                    model: None,
                }),
            )
            .re(&spawn_id)
            .into_event(),
        );
        s.apply(&verdict_by(&reviewer, crate::event::Verdict::Ready, sha));
        assert!(
            kept_verdict(&s).refused.is_some(),
            "a reviewer whose spawn failed never became independent review evidence"
        );
    }

    #[test]
    fn a_verdict_refused_before_a_later_promotion_stays_refused() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let mut s = State::default();
        s.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, sha));
        let verdict = verdict_by("agent:h/s/x", crate::event::Verdict::Ready, sha);
        let written = verdict.ts;
        s.apply(&verdict);
        assert!(kept_verdict(&s).refused.is_some());
        let mut promotion = role("agent:h/s/x", Level::DomainLead);
        promotion.ts = written + chrono::Duration::minutes(1);
        s.apply(&promotion);
        assert!(
            kept_verdict(&s).refused.is_some(),
            "a promotion after the verdict must not make the old verdict independent evidence"
        );
    }

    #[test]
    fn a_roots_ready_tell_binds_nothing_and_its_changes_still_lands() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let t0 = Utc::now();
        let mut s = State::default();
        for id in ["agent:h/s/dv-7", "agent:h/s/root"] {
            s.agents.insert(
                id.into(),
                Agent {
                    bg_job: false,
                    life: String::new(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state: AgentState::Idle,
                    since: t0,
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: None,
                },
            );
        }
        s.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, sha));
        s.apply(&role("agent:h/s/root", Level::RootCoordinator));
        // A root's READY-shaped tell — "VERDICT: READY .. posted" — is an announcement,
        // not a claim of work: it binds no implementer, so its CHANGES lands as a veto.
        s.apply(&ready_by("agent:h/s/root", "o/r", 7, sha));
        assert_eq!(s.implementer_of("o/r", 7), Some("agent:h/s/dv-7"));
        s.apply(&verdict_by(
            "agent:h/s/root",
            crate::event::Verdict::Changes,
            sha,
        ));
        let v = kept_verdict(&s);
        assert_eq!(
            (&v.by, &v.verdict, &v.refused),
            (
                &"agent:h/s/root".to_string(),
                &crate::event::Verdict::Changes,
                &None
            )
        );
    }

    #[test]
    fn a_verdict_at_a_new_sha_replaces_and_merge_done_spends_it() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let mut s = State::default();
        s.apply(&role("agent:h/s/lead", Level::DomainLead));
        // Nobody announced the PR yet, so the root names the lead its reviewer (#1265).
        s.apply(&role("agent:h/s/root", Level::RootCoordinator));
        s.apply(&naming("agent:h/s/root", "agent:h/s/lead"));
        s.apply(&verdict_by(
            "agent:h/s/lead",
            crate::event::Verdict::Ready,
            sha,
        ));
        let mut later = verdict_by(
            "agent:h/s/lead",
            crate::event::Verdict::Changes,
            "ffffffffffffffffffffffffffffffffffffffff",
        );
        later.ts += chrono::Duration::hours(1);
        s.apply(&later);
        let v = kept_verdict(&s);
        assert_eq!(v.verdict, crate::event::Verdict::Changes);
        // An older verdict arriving late does not move it back.
        let mut older = verdict_by("agent:h/s/lead", crate::event::Verdict::Ready, sha);
        older.ts -= chrono::Duration::hours(1);
        s.apply(&older);
        assert_eq!(kept_verdict(&s).verdict, crate::event::Verdict::Changes);
        // The implementer binding lasts until the merge spends it, unlike the READY tell's
        // own report, which the sender's next tell overwrites.
        s.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, sha));
        assert_eq!(s.implementer_of("o/r", 7), Some("agent:h/s/dv-7"));
        s.reports.clear();
        s.recent_tells.clear();
        s.mail.clear();
        s.mail
            .retain(|_, m| !matches!(m.state(), crate::tell::MailState::Delivered { .. }));
        assert_eq!(s.implementer_of("o/r", 7), Some("agent:h/s/dv-7"));
        let mut done = agent_ev(Known::MergeDone(MergeDone {
            repo: "o/r".into(),
            pr: 7,
            sha: sha.into(),
            commit: None,
            skip_review: None,
        }))
        .into_event();
        done.ts = later.ts + chrono::Duration::hours(1);
        s.apply(&done);
        assert!(matches!(
            s.prs["o/r#7"],
            crate::pr_lifecycle::PrLifecycle::Ended(_)
        ));
    }

    #[test]
    fn a_review_posted_without_its_attempt_is_not_counted() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let mut s = State::default();
        s.apply(
            &agent_ev(Known::ReviewPosted(crate::event::ReviewPosted {
                repo: "o/r".into(),
                pr: 7,
                sha: sha.into(),
                findings: 0,
            }))
            .into_event(),
        );
        let Some(crate::pr_lifecycle::PrLifecycle::Open(open)) = s.prs.get("o/r#7") else {
            panic!("the unordered evidence was not kept")
        };
        assert!(
            matches!(open.review, crate::pr_lifecycle::ReviewState::NotRequired),
            "a post alone is no review evidence: {:?}",
            open.review
        );
        assert!(open.implementer.is_none() && open.ready.is_none());
    }

    #[test]
    fn a_ready_tells_casing_still_counts_as_review_evidence() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let mut e = ev(
            ActorKind::Agent,
            Known::MsgSent(MsgSent {
                to: "agent:h/s/lead".into(),
                kind: "ready".into(),
                reference: "o/r#7".into(),
                text: format!("gates green at {sha}"),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        e.actor.id = "agent:h/s/dv-7".into();
        let mut s = State::default();
        s.apply(&e.into_event());
        assert!(
            s.open_pr("o/r", 7).is_some_and(|open| open.ready.is_some()),
            "the pre-lifecycle review scan accepted READY case-insensitively"
        );
    }

    #[test]
    fn a_review_handoff_moves_to_the_replacement_only_once_it_is_up() {
        use crate::pr_lifecycle::ReviewState;
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let worker = "agent:h/s/dv-7";
        let first = format!("agent:h/s/s-rv7-{}", &sha[..8]);
        let next = "agent:h/s/cx-rv7-01234567";
        let mut s = State::default();
        s.apply(&ready_by(worker, "o/r", 7, sha));
        let name = format!("s-rv7-{}", &sha[..8]);
        let request: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": name, "agent": first, "host": "h", "session": "s",
            "repo": "o/r", "branch": name, "profile": "sonnet", "brief": "",
            "why": format!(
                "{worker} READY o/r#7 at {}; profile devin has review = \"sonnet\"",
                &sha[..8]
            )
        }))
        .unwrap();
        let req = ev(ActorKind::Host, Known::SpawnRequested(Box::new(request)));
        let spawn_id = req.id.clone();
        s.apply(&req.into_event());
        let task = format!("task:r/s-rv7-{}", &sha[..8]);
        s.apply(
            &ev(
                ActorKind::Host,
                Known::TaskCreated(TaskCreated {
                    title: format!("review o/r#7 at {}", &sha[..8]),
                    url: None,
                }),
            )
            .task(&task)
            .into_event(),
        );
        s.apply(
            &from(
                "host:h",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: first.clone(),
                    ok: true,
                    pane: None,
                    worktree: None,
                    error: None,
                    model: None,
                }),
            )
            .re(&spawn_id)
            .into_event(),
        );
        let replacement: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "cx-rv7-01234567", "agent": next, "host": "h", "session": "s",
            "repo": "o/r", "branch": "cx-rv7-01234567", "profile": "sonnet", "brief": "",
            "replaces": first, "why": "handoff"
        }))
        .unwrap();
        let replacement_req = ev(
            ActorKind::Host,
            Known::SpawnRequested(Box::new(replacement)),
        );
        let replacement_id = replacement_req.id.clone();
        s.apply(&replacement_req.into_event());
        s.apply(
            &ev(
                ActorKind::Host,
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: next.into(),
                    ok: true,
                    pane: None,
                    worktree: None,
                    error: None,
                    model: None,
                }),
            )
            .re(&replacement_id)
            .into_event(),
        );
        // A handoff writes the task move before the replacement is up. The review must not
        // become accountable to a pane that does not exist yet (and perhaps never will).
        s.apply(
            &ev(
                ActorKind::Host,
                Known::TaskAssigned(TaskAssigned {
                    expect: None,
                    agent: next.into(),
                    lead: None,
                }),
            )
            .task(&task)
            .into_event(),
        );
        let reviewer = match &s.open_pr("o/r", 7).unwrap().review {
            ReviewState::Running { reviewer, .. } => reviewer.clone(),
            other => panic!("running: {other:?}"),
        };
        assert_eq!(reviewer, first);
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: next.into(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state: AgentState::Working,
                }),
            )
            .into_event(),
        );
        let reviewer = match &s.open_pr("o/r", 7).unwrap().review {
            ReviewState::Running { reviewer, .. } => reviewer.clone(),
            other => panic!("running: {other:?}"),
        };
        assert_eq!(reviewer, next);
    }

    /// A reviewer spawn folded through `spawn.requested`; its result is still open.
    fn requested_review() -> (State, String, String, String) {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let worker = "agent:h/s/dv-7";
        let reviewer = format!("agent:h/s/s-rv7-{}", &sha[..8]);
        let mut s = State::default();
        s.apply(&ready_by(worker, "o/r", 7, sha));
        let name = format!("s-rv7-{}", &sha[..8]);
        let request: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": name, "agent": reviewer, "host": "h", "session": "s",
            "repo": "o/r", "branch": name, "profile": "sonnet", "brief": "",
            "why": format!(
                "{worker} READY o/r#7 at {}; profile devin has review = \"sonnet\"",
                &sha[..8]
            )
        }))
        .unwrap();
        let req = ev(ActorKind::Host, Known::SpawnRequested(Box::new(request)));
        let spawn_id = req.id.clone();
        s.apply(&req.into_event());
        let task = format!("task:r/s-rv7-{}", &sha[..8]);
        (s, reviewer, task, spawn_id)
    }

    /// A reviewer spawn folded through `spawn.result` ok.
    fn running_review() -> (State, String, String) {
        let (mut s, reviewer, task, spawn_id) = requested_review();
        s.apply(
            &from(
                "host:h",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: reviewer.clone(),
                    ok: true,
                    pane: None,
                    worktree: None,
                    error: None,
                    model: None,
                }),
            )
            .re(&spawn_id)
            .into_event(),
        );
        (s, reviewer, task)
    }

    /// #713: the GENERIC brief's mismatch stop — `HEAD is <x>, not <sha8>: not reviewed` as a
    /// BLOCKED keyed at the PR — folds the running review back to due once, so the host can
    /// start the light-form retry without waiting for a lead.
    #[test]
    fn a_reviewers_head_mismatch_report_re_dues_the_review_once() {
        use crate::pr_lifecycle::ReviewState;
        let (mut s, reviewer, _) = running_review();
        let blocked = |by: &str, reference: &str, text: &str| {
            from(
                by,
                Known::MsgSent(crate::event::MsgSent {
                    to: "agent:h/s/lead".into(),
                    kind: "BLOCKED".into(),
                    reference: reference.into(),
                    text: text.into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            )
            .into_event()
        };
        let mismatch = "HEAD is aaaa1111aaaa1111, not 01234567: not reviewed";
        // A plain blocker, the same text from somebody else, and the same shape keyed
        // elsewhere are not the reviewer's mismatch report.
        s.apply(&blocked(&reviewer, "o/r#7", "the gates do not pass"));
        s.apply(&blocked("agent:h/s/dv-7", "o/r#7", mismatch));
        s.apply(&blocked(&reviewer, "o/r#99", mismatch));
        assert!(
            matches!(
                s.open_pr("o/r", 7).unwrap().review,
                ReviewState::Running { .. }
            ),
            "none of those re-asked: {:?}",
            s.open_pr("o/r", 7).unwrap().review
        );
        s.apply(&blocked(&reviewer, "o/r#7", mismatch));
        assert!(
            matches!(s.open_pr("o/r", 7).unwrap().review, ReviewState::Due { .. }),
            "the attempt failed rather than finished: {:?}",
            s.open_pr("o/r", 7).unwrap().review
        );
        // #2830: nobody waits for one that said it does not review, also after a second stop, which
        // leaves its attempt running.
        s.apply(&agent_up(&reviewer));
        assert!(waited(&s, PR_SHA, Utc::now()).is_empty());
        // Nor is the sha reviewed: a queued reviewer is still of use.
        assert_eq!(s.review_taken("o/r", 7, Utc::now()), None);
        let (mut twice, ..) = running_review();
        twice.apply(&agent_up(&reviewer));
        assert_eq!(waited(&twice, PR_SHA, Utc::now()).len(), 1);
        if let Some(crate::pr_lifecycle::PrLifecycle::Open(open)) = twice.prs.get_mut("o/r#7") {
            open.review_mismatches.push(PR_SHA.into());
        }
        twice.apply(&blocked(&reviewer, "o/r#7", mismatch));
        let review = &twice.open_pr("o/r", 7).unwrap().review;
        assert!(matches!(review, ReviewState::Running { .. }), "{review:?}");
        assert!(waited(&twice, PR_SHA, Utc::now()).is_empty());
    }

    #[test]
    fn a_failed_reviewer_spawn_moves_the_review_to_gone_and_a_late_result_does_not_reopen_it() {
        use crate::pr_lifecycle::ReviewState;
        let (mut s, reviewer, _, spawn_id) = requested_review();
        let result = |ok: bool, error: Option<&str>| {
            from(
                "host:h",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: reviewer.clone(),
                    ok,
                    pane: None,
                    worktree: None,
                    error: error.map(str::to_string),
                    model: None,
                }),
            )
            .re(&spawn_id)
            .into_event()
        };
        s.apply(&result(false, Some("no pane")));
        let ReviewState::Gone { why, .. } = &s.open_pr("o/r", 7).unwrap().review else {
            panic!("a failed reviewer spawn is gone: {:?}", s.open_pr("o/r", 7))
        };
        assert_eq!(why, "its spawn failed: no pane");
        s.apply(&result(true, None));
        assert!(
            matches!(
                s.open_pr("o/r", 7).unwrap().review,
                ReviewState::Gone { .. }
            ),
            "a late ok of the failed spawn reopened the review"
        );
    }

    #[test]
    fn only_the_accepted_retire_of_the_reviewer_moves_the_review_to_gone() {
        use crate::pr_lifecycle::ReviewState;
        let (s, reviewer, _) = running_review();
        let req = from(
            "agent:h/s/lead",
            Known::RetireRequested(RetireRequested {
                agent: reviewer.clone(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            }),
        );
        let retire_id = req.id.clone();
        let mut base = s;
        base.apply(&req.into_event());
        let result = |host: &str, ok: bool| {
            from(
                host,
                Known::RetireResult(RetireResult::new(
                    reviewer.clone(),
                    if ok {
                        crate::event::RetireOutcome::Retired
                    } else {
                        crate::event::RetireOutcome::Refused
                    },
                    "retired".into(),
                )),
            )
            .re(&retire_id)
            .into_event()
        };
        for (host, ok, what) in [
            ("host:other", true, "another host's answer"),
            ("host:h", false, "a failed retire"),
        ] {
            let mut s = base.clone();
            s.apply(&result(host, ok));
            assert!(
                matches!(
                    s.open_pr("o/r", 7).unwrap().review,
                    ReviewState::Running { .. }
                ),
                "{what} moved the review"
            );
        }
        // #507: a retire superseded by a newer life of the reviewer retires nobody.
        let mut s = base.clone();
        let respawn: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "x", "agent": reviewer, "host": "h", "session": "s", "repo": "o/r",
            "branch": "b", "profile": "p", "brief": "x", "why": "respawn"
        }))
        .unwrap();
        s.apply(&from("agent:h/s/lead", Known::SpawnRequested(Box::new(respawn))).into_event());
        s.apply(&result("host:h", true));
        assert!(
            matches!(
                s.open_pr("o/r", 7).unwrap().review,
                ReviewState::Running { .. }
            ),
            "a superseded retire moved the review"
        );
        // An expired request a removal answers after all (#507) does end it.
        let mut s = base.clone();
        s.apply(
            &from(
                "host:h",
                Known::RetireResult(RetireResult::new(
                    reviewer.clone(),
                    crate::event::RetireOutcome::Expired,
                    "expired".into(),
                )),
            )
            .re(&retire_id)
            .into_event(),
        );
        assert!(matches!(
            s.open_pr("o/r", 7).unwrap().review,
            ReviewState::Running { .. }
        ));
        s.apply(&result("host:h", true));
        assert!(matches!(
            s.open_pr("o/r", 7).unwrap().review,
            ReviewState::Gone { .. }
        ));
        let mut s = base;
        s.apply(&result("host:h", true));
        let ReviewState::Gone { why, .. } = &s.open_pr("o/r", 7).unwrap().review else {
            panic!("the accepted retire did not end the review: {s:?}")
        };
        assert_eq!(why, "its agent is retired");
    }

    /// #712: the reducer, not only the scanning host, folds a duplicate review-rule ask of an
    /// open one to nothing. A later lifecycle move does not invalidate the first ask.
    #[test]
    fn a_review_rule_retire_folds_once_while_open() {
        use crate::pr_lifecycle::ReviewState;
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let (mut s, reviewer, _) = running_review();
        s.apply(
            &from(
                "host:h",
                Known::AgentUp(AgentUp {
                    agent: reviewer.clone(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state: AgentState::Idle,
                }),
            )
            .into_event(),
        );
        let stretch = s.agents[&reviewer].stretch().to_rfc3339();
        let ask = || {
            from(
                "host:h",
                Known::RetireRequested(RetireRequested {
                    agent: reviewer.clone(),
                    host: "h".into(),
                    decide: None,
                    rule: Some(crate::state::RECORDED_RETIRE_RULE.into()),
                    replace_lead: None,
                }),
            )
            .re(&stretch)
            .into_event()
        };
        let count = |s: &State| {
            s.retires
                .values()
                .filter(|r| {
                    r.request.agent == reviewer
                        && r.request.rule.as_deref() == Some(crate::state::RECORDED_RETIRE_RULE)
                })
                .count()
        };
        s.apply(
            &from(
                &reviewer,
                Known::ReviewPosted(ReviewPosted {
                    repo: "o/r".into(),
                    pr: 7,
                    sha: sha.into(),
                    findings: 1,
                }),
            )
            .into_event(),
        );
        assert!(matches!(
            s.open_pr("o/r", 7).unwrap().review,
            ReviewState::Reviewed { .. }
        ));
        s.apply(&ready_by(
            "agent:h/s/dv-7",
            "o/r",
            7,
            "abcdef0123456789abcdef0123456789abcdef01",
        ));
        assert!(
            !matches!(
                s.open_pr("o/r", 7).unwrap().review,
                ReviewState::Reviewed { .. }
            ),
            "the newer READY moved the review lifecycle on"
        );
        s.apply(&ask());
        assert_eq!(count(&s), 1, "the ask was decided on the recorded review");
        s.apply(&ask());
        assert_eq!(count(&s), 1, "a duplicate of the open ask folds nothing");
    }

    #[test]
    fn a_reviewer_back_up_clears_the_reviews_down_clock() {
        use crate::pr_lifecycle::ReviewState;
        let (mut s, reviewer, _) = running_review();
        let up = |state: AgentState| {
            from(
                "host:h",
                Known::AgentUp(AgentUp {
                    agent: reviewer.clone(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state,
                }),
            )
            .into_event()
        };
        s.apply(&up(AgentState::Working));
        s.apply(
            &from(
                "host:h",
                Known::AgentDown(AgentDown {
                    agent: reviewer.clone(),
                    reason: None,
                    session: None,
                }),
            )
            .into_event(),
        );
        let ReviewState::Running { down_since, .. } = &s.open_pr("o/r", 7).unwrap().review else {
            panic!("not running")
        };
        assert!(down_since.is_some(), "the down did not start the clock");
        s.apply(&up(AgentState::Working));
        let ReviewState::Running { down_since, .. } = &s.open_pr("o/r", 7).unwrap().review else {
            panic!("not running")
        };
        assert_eq!(*down_since, None, "the up did not clear the clock");
    }

    /// #533: a refused older `agent.up` is refused for the PR lifecycle too.
    #[test]
    fn a_stale_reviewer_up_does_not_clear_the_down_clock() {
        use crate::pr_lifecycle::ReviewState;
        let (mut s, reviewer, _) = running_review();
        let up = || {
            from(
                "host:h",
                Known::AgentUp(AgentUp {
                    agent: reviewer.clone(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state: AgentState::Working,
                }),
            )
            .into_event()
        };
        let mut late = up();
        late.id = ulid::Ulid::from_parts(1, 1).to_string();
        s.apply(&up());
        s.apply(
            &from(
                "host:h",
                Known::AgentDown(AgentDown {
                    agent: reviewer.clone(),
                    reason: None,
                    session: None,
                }),
            )
            .into_event(),
        );
        s.apply(&late);
        let ReviewState::Running { down_since, .. } = &s.open_pr("o/r", 7).unwrap().review else {
            panic!("not running")
        };
        assert!(
            down_since.is_some(),
            "a refused up stopped the review clock"
        );
    }

    #[test]
    fn a_stale_reviewer_down_of_an_older_session_does_not_start_the_down_clock() {
        use crate::pr_lifecycle::ReviewState;
        let (mut s, reviewer, _) = running_review();
        let up = from(
            "host:h",
            Known::AgentUp(AgentUp {
                agent: reviewer.clone(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Working,
            }),
        )
        .into_event();
        let session = up.id.clone();
        s.apply(&up);
        s.apply(
            &from(
                "host:h",
                Known::AgentDown(AgentDown {
                    agent: reviewer.clone(),
                    reason: None,
                    session: Some("01OLDSESSION".into()),
                }),
            )
            .into_event(),
        );
        let ReviewState::Running { down_since, .. } = &s.open_pr("o/r", 7).unwrap().review else {
            panic!("not running")
        };
        assert_eq!(*down_since, None, "a stale down started the review clock");
        assert!(
            s.agents.contains_key(&reviewer),
            "the canonical reducer took the stale down"
        );
        s.apply(
            &from(
                "host:h",
                Known::AgentDown(AgentDown {
                    agent: reviewer.clone(),
                    reason: None,
                    session: Some(session),
                }),
            )
            .into_event(),
        );
        let ReviewState::Running { down_since, .. } = &s.open_pr("o/r", 7).unwrap().review else {
            panic!("not running")
        };
        assert!(
            down_since.is_some(),
            "the current session's down did not count"
        );
    }

    /// #456 reader half: `pr.state` folds the newest observation per PR, refuses an older
    /// one, prunes a closed PR's a day later, and a snapshot from before the field still loads.
    #[test]
    fn pr_state_keeps_the_newest_observation_per_pr() {
        // #456: also the phase table, merged terminal and closed reopening.
        use crate::event::{PrChecks, PrPhase, PrState};
        let obs = |mins: i64, state: PrPhase, checks| {
            let mut e = ev(
                ActorKind::Host,
                Known::PrState(PrState {
                    repo: "o/r".into(),
                    pr: 7,
                    state,
                    head: Some("abc".into()),
                    checks: Some(checks),
                    review: None,
                    mergeable: None,
                    ci: None,
                    title: None,
                }),
            )
            .into_event();
            e.ts = DateTime::from_timestamp(1_700_000_000 + mins * 60, 0).unwrap();
            e
        };
        let mut s = State::default();
        s.apply(&obs(10, PrPhase::Open, PrChecks::Pass));
        s.apply(&obs(5, PrPhase::Open, PrChecks::Fail));
        let key = State::verdict_key("o/r", 7);
        assert_eq!(
            s.pr_states[&key].state.checks,
            Some(PrChecks::Pass),
            "older refused"
        );
        s.apply(&obs(20, PrPhase::Merged, PrChecks::Pass));
        assert_eq!(s.pr_states[&key].state.state, PrPhase::Merged);
        for (m, late) in [
            (21, PrPhase::Open),
            (22, PrPhase::Draft),
            (23, PrPhase::Closed),
        ] {
            s.apply(&obs(m, late, PrChecks::Pass));
            assert_eq!(
                s.pr_states[&key].state.state,
                PrPhase::Merged,
                "merged is terminal: {late:?} refused"
            );
        }
        let mut r = State::default();
        r.apply(&obs(10, PrPhase::Closed, PrChecks::Pass));
        r.apply(&obs(11, PrPhase::Open, PrChecks::Pass));
        assert_eq!(
            r.pr_states[&key].state.state,
            PrPhase::Open,
            "a closed PR reopens"
        );
        r.apply(&obs(9, PrPhase::Closed, PrChecks::Pass));
        assert_eq!(
            r.pr_states[&key].state.state,
            PrPhase::Open,
            "a late older one is refused"
        );
        let mut later = obs(20 + 25 * 60, PrPhase::Merged, PrChecks::Pass);
        later.body = Body::Known(Known::PrState(PrState {
            repo: "o/r".into(),
            pr: 8,
            state: PrPhase::Open,
            head: None,
            checks: None,
            review: None,
            mergeable: None,
            ci: None,
            title: None,
        }));
        let mut t = State::default();
        t.apply(&obs(20, PrPhase::Closed, PrChecks::Pass));
        t.apply(&later);
        assert!(
            !t.pr_states.contains_key(&key),
            "a closed PR's is pruned a day on"
        );
        // #855: an open PR nobody re-observed for a month (its repository disconnected, its
        // lookup failing) ends; a younger open one stands.
        let mut u = State::default();
        u.apply(&obs(20, PrPhase::Open, PrChecks::Pass));
        let other = |days: i64| {
            let mut e = obs(20 + days * 24 * 60, PrPhase::Open, PrChecks::Pass);
            e.body = later.body.clone();
            e
        };
        u.apply(&other(29));
        assert!(u.pr_states.contains_key(&key), "29 days: kept");
        u.apply(&other(31));
        assert!(!u.pr_states.contains_key(&key), "31 days: ended");
        assert_eq!(u.pr_states.len(), 1, "the PR just observed stands");
        let mut snapshot = serde_json::to_value(&s).unwrap();
        snapshot.as_object_mut().unwrap().remove("pr_states");
        let old: State = serde_json::from_value(snapshot).unwrap();
        assert!(
            old.pr_states.is_empty(),
            "a snapshot from before the field loads"
        );
    }

    /// #454: a READY at a new sha while the first reviewer is still up. The host's handoff moves
    /// the review to Running at the new sha naming that reviewer, and its earlier spawn proves
    /// its verdict there; nobody else's does. Without the host's handoff (or for another
    /// reviewer, or from an agent) the review stays Due and today's spawn path runs.
    #[test]
    fn a_host_handoff_gives_the_new_sha_to_the_standing_reviewer_and_proves_only_it() {
        use crate::pr_lifecycle::ReviewState;
        let (old, new) = (
            "0123456789abcdef0123456789abcdef01234567",
            "ffffffffffffffffffffffffffffffffffffffff",
        );
        let worker = "agent:h/s/dv-7";
        let reviewer = format!("agent:h/s/s-rv7-{}", &old[..8]);
        let mut s = State::default();
        s.apply(&ready_by(worker, "o/r", 7, old));
        let name = format!("s-rv7-{}", &old[..8]);
        let request: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": name, "agent": reviewer, "host": "h", "session": "s",
            "repo": "o/r", "branch": name, "profile": "sonnet", "brief": "",
            "why": format!("{worker} READY o/r#7 at {}; profile devin has review = \"sonnet\"", &old[..8])
        }))
        .unwrap();
        let req = ev(ActorKind::Host, Known::SpawnRequested(Box::new(request)));
        let spawn_id = req.id.clone();
        s.apply(&req.into_event());
        s.apply(&crate::state::tests::spawn_answer(
            "h",
            &spawn_id,
            SpawnResult {
                branch: None,
                agent: reviewer.clone(),
                ok: true,
                pane: None,
                worktree: None,
                error: None,
                model: None,
            },
        ));
        s.apply(
            &from(
                &reviewer,
                Known::ReviewPosted(crate::event::ReviewPosted {
                    repo: "o/r".into(),
                    pr: 7,
                    sha: old.into(),
                    findings: 1,
                }),
            )
            .into_event(),
        );
        assert!(matches!(
            s.open_pr("o/r", 7).unwrap().review,
            ReviewState::Reviewed { .. }
        ));
        s.apply(&ready_by(worker, "o/r", 7, new));
        let open = s.open_pr("o/r", 7).unwrap();
        assert!(matches!(open.review, ReviewState::Due { .. }));
        assert_eq!(open.last_reviewer.as_deref(), Some(reviewer.as_str()));
        let handoff = |by: ActorKind, id: &str, who: &str| {
            let mut e = ev(
                by,
                Known::ReviewHandoff(crate::event::ReviewHandoff {
                    repo: "o/r".into(),
                    pr: 7,
                    sha: new.into(),
                    reviewer: who.into(),
                    spawn: spawn_id.clone(),
                    task: "task:p/rv".into(),
                }),
            );
            e.actor.id = id.into();
            e.into_event()
        };
        // Fallback: an agent's handoff, or one naming another reviewer, moves nothing.
        for e in [
            handoff(ActorKind::Agent, "agent:h/s/a", &reviewer),
            handoff(ActorKind::Host, "host:h", "agent:h/s/other"),
        ] {
            let mut f = s.clone();
            f.apply(&e);
            assert!(matches!(
                f.open_pr("o/r", 7).unwrap().review,
                ReviewState::Due { .. }
            ));
        }
        s.apply(&handoff(ActorKind::Host, "host:h", &reviewer));
        let open = s.open_pr("o/r", 7).unwrap();
        let ReviewState::Running {
            sha, reviewer: r, ..
        } = &open.review
        else {
            panic!("not running: {:?}", open.review)
        };
        assert_eq!((sha.as_str(), r), (new, &reviewer));
        // A verdict by the standing reviewer at the new sha counts; another agent's does not.
        let mut by_other = s.clone();
        by_other.apply(&verdict_by_agent("agent:h/s/other", new));
        assert!(
            matches!(
                by_other.verdict_of("o/r", 7),
                Some(crate::pr_lifecycle::VerdictState::Refused { .. })
            ),
            "{:?}",
            by_other.verdict_of("o/r", 7)
        );
        s.apply(&verdict_by_agent(&reviewer, new));
        assert!(
            matches!(
                s.verdict_of("o/r", 7),
                Some(crate::pr_lifecycle::VerdictState::Ready { by, .. }) if *by == reviewer
            ),
            "{:?}",
            s.verdict_of("o/r", 7)
        );
        // Its post at the new sha counts too.
        s.apply(
            &from(
                &reviewer,
                Known::ReviewPosted(crate::event::ReviewPosted {
                    repo: "o/r".into(),
                    pr: 7,
                    sha: new.into(),
                    findings: 0,
                }),
            )
            .into_event(),
        );
        assert!(matches!(
            s.open_pr("o/r", 7).unwrap().review,
            ReviewState::Reviewed { findings: 0, .. }
        ));
    }

    fn verdict_by_agent(agent: &str, sha: &str) -> Event {
        let mut e = ev(
            ActorKind::Agent,
            Known::ReviewVerdict(ReviewVerdict {
                repo: "o/r".into(),
                pr: 7,
                sha: sha.into(),
                verdict: crate::event::Verdict::Ready,
                at_head: None,
            }),
        );
        e.actor.id = agent.into();
        e.into_event()
    }

    #[test]
    fn reviewer_events_move_the_review_lifecycle_and_closing_without_one_ends_it_gone() {
        use crate::pr_lifecycle::ReviewState;
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let worker = "agent:h/s/dv-7";
        let reviewer = format!("agent:h/s/s-rv7-{}", &sha[..8]);
        let mut s = State::default();
        s.apply(&ready_by(worker, "o/r", 7, sha));
        let name = format!("s-rv7-{}", &sha[..8]);
        let request: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": name, "agent": reviewer, "host": "h", "session": "s",
            "repo": "o/r", "branch": name, "profile": "sonnet", "brief": "",
            "why": format!(
                "{worker} READY o/r#7 at {}; profile devin has review = \"sonnet\"",
                &sha[..8]
            )
        }))
        .unwrap();
        let req = ev(ActorKind::Host, Known::SpawnRequested(Box::new(request)));
        let spawn_id = req.id.clone();
        s.apply(&req.into_event());
        let open = s.open_pr("o/r", 7).expect("an open PR lifecycle");
        let ReviewState::Requested {
            task,
            reviewer: named,
            ..
        } = &open.review
        else {
            panic!(
                "the reviewer spawn did not move the review to requested: {:?}",
                open.review
            )
        };
        assert_eq!(named, &reviewer);
        let task = task.clone();
        // The task writes land as serve writes them; its assignment keeps the same reviewer.
        s.apply(
            &ev(
                ActorKind::Host,
                Known::TaskCreated(TaskCreated {
                    title: format!("review o/r#7 at {}", &sha[..8]),
                    url: None,
                }),
            )
            .task(&task)
            .into_event(),
        );
        let assigned = ev(
            ActorKind::Host,
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: reviewer.clone(),
                lead: Some("agent:h/s/lead".into()),
            }),
        )
        .task(&task)
        .into_event();
        let assignment = assigned.id.clone();
        s.apply(&assigned);
        // #460: the sequencer refuses the reviewer's `completed` until its REVIEW exists; a
        // cancel stays the lead's call.
        let state_change = |state| {
            from(
                &reviewer,
                Known::TaskState(TaskStateChanged {
                    state,
                    reason: None,
                }),
            )
            .task(&task)
            .re(&assignment)
            .into_event()
        };
        // Another agent's `review.posted` is not the independent reviewer's evidence.
        s.apply(
            &from(
                "agent:h/s/other",
                Known::ReviewPosted(crate::event::ReviewPosted {
                    repo: "o/r".into(),
                    pr: 7,
                    sha: sha.into(),
                    findings: 0,
                }),
            )
            .into_event(),
        );
        assert!(matches!(
            s.open_pr("o/r", 7).unwrap().review,
            ReviewState::Requested { .. }
        ));
        assert!(
            s.refuses_task_event(&state_change(TaskState::Completed))
                .is_some()
        );
        // The reviewer's own post, kept pending until its spawn result lands, counts.
        let mut pending = s.clone();
        pending.apply(
            &from(
                &reviewer,
                Known::ReviewPosted(crate::event::ReviewPosted {
                    repo: "o/r".into(),
                    pr: 7,
                    sha: sha.into(),
                    findings: 0,
                }),
            )
            .into_event(),
        );
        assert!(matches!(
            pending.open_pr("o/r", 7).unwrap().review,
            ReviewState::Requested { .. }
        ));
        assert_eq!(
            pending.refuses_task_event(&state_change(TaskState::Completed)),
            None
        );
        s.apply(
            &from(
                "host:h",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: reviewer.clone(),
                    ok: true,
                    pane: None,
                    worktree: None,
                    error: None,
                    model: None,
                }),
            )
            .re(&spawn_id)
            .into_event(),
        );
        assert!(matches!(
            s.open_pr("o/r", 7).unwrap().review,
            ReviewState::Running { .. }
        ));
        let why = s
            .refuses_task_event(&state_change(TaskState::Completed))
            .expect("a completed review task without its REVIEW is refused");
        assert!(why.contains("no REVIEW at"), "{why}");
        assert!(
            s.refuses_task_event(&state_change(TaskState::Canceled))
                .is_none()
        );
        // Closing the task before the evidence lands is Gone; in the other ordering the
        // reviewer posts first and the same close changes nothing.
        let mut closed = s.clone();
        closed.apply(
            &from(
                &reviewer,
                Known::TaskState(TaskStateChanged {
                    state: TaskState::Completed,
                    reason: None,
                }),
            )
            .task(&task)
            .into_event(),
        );
        assert!(matches!(
            closed.open_pr("o/r", 7).unwrap().review,
            ReviewState::Gone { .. }
        ));
        s.apply(
            &from(
                &reviewer,
                Known::ReviewPosted(crate::event::ReviewPosted {
                    repo: "o/r".into(),
                    pr: 7,
                    sha: sha.into(),
                    findings: 2,
                }),
            )
            .into_event(),
        );
        assert!(matches!(
            s.open_pr("o/r", 7).unwrap().review,
            ReviewState::Reviewed { findings: 2, .. }
        ));
        assert!(
            s.refuses_task_event(&state_change(TaskState::Completed))
                .is_none(),
            "with its REVIEW the reviewer closes its task"
        );
        s.apply(
            &from(
                &reviewer,
                Known::TaskState(TaskStateChanged {
                    state: TaskState::Completed,
                    reason: None,
                }),
            )
            .task(&task)
            .into_event(),
        );
        assert!(matches!(
            s.open_pr("o/r", 7).unwrap().review,
            ReviewState::Reviewed { findings: 2, .. }
        ));
    }

    #[test]
    fn a_review_spawn_must_be_the_review_marker_spawn_for_that_worker() {
        use crate::pr_lifecycle::ReviewState;
        let sha = "0123456789abcdef0123456789abcdef01234567";
        for (why, what) in [
            (
                format!("agent:h/s/dv-7 READY o/r#7 at {}; profile devin", &sha[..8]),
                "a spawn merely echoing the READY",
            ),
            (
                format!(
                    "agent:h/s/other READY o/r#7 at {}; profile devin has review = \"sonnet\"",
                    &sha[..8]
                ),
                "a review spawn of another worker",
            ),
        ] {
            let mut s = State::default();
            s.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, sha));
            let request: SpawnRequested = serde_json::from_value(serde_json::json!({
                "name": "s-rv7-x", "agent": "agent:h/s/s-rv7-x", "host": "h", "session": "s",
                "repo": "o/r", "branch": "s-rv7-x", "profile": "sonnet", "brief": "",
                "why": why
            }))
            .unwrap();
            s.apply(&ev(ActorKind::Host, Known::SpawnRequested(Box::new(request))).into_event());
            assert!(
                matches!(s.open_pr("o/r", 7).unwrap().review, ReviewState::Due { .. }),
                "{what} moved the review"
            );
        }
    }

    #[test]
    fn a_review_handoff_counts_only_the_replacing_spawn() {
        use crate::pr_lifecycle::ReviewState;
        let (mut s, first, task) = running_review();
        let next = "agent:h/s/cx-rv7-01234567";
        s.apply(
            &from(
                "host:h",
                Known::AgentUp(AgentUp {
                    agent: next.into(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state: AgentState::Working,
                }),
            )
            .into_event(),
        );
        let assign = || {
            ev(
                ActorKind::Host,
                Known::TaskAssigned(TaskAssigned {
                    expect: None,
                    agent: next.into(),
                    lead: None,
                }),
            )
            .task(&task)
            .into_event()
        };
        s.apply(&assign());
        let ReviewState::Running { reviewer, .. } = &s.open_pr("o/r", 7).unwrap().review else {
            panic!("not running")
        };
        assert_eq!(
            reviewer, &first,
            "an up agent with no replacing spawn took the review"
        );
        let request: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "cx-rv7-01234567", "agent": next, "host": "h", "session": "s",
            "repo": "o/r", "branch": "cx-rv7-01234567", "profile": "sonnet", "brief": "",
            "replaces": first, "why": "handoff"
        }))
        .unwrap();
        let request_ev = ev(ActorKind::Host, Known::SpawnRequested(Box::new(request)));
        let request_id = request_ev.id.clone();
        s.apply(&request_ev.into_event());
        s.apply(
            &ev(
                ActorKind::Host,
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: next.into(),
                    ok: true,
                    pane: None,
                    worktree: None,
                    error: None,
                    model: None,
                }),
            )
            .re(&request_id)
            .into_event(),
        );
        s.apply(&assign());
        let ReviewState::Running { reviewer, .. } = &s.open_pr("o/r", 7).unwrap().review else {
            panic!("not running")
        };
        assert_eq!(reviewer, next, "the replacing spawn did not take over");
    }

    #[test]
    fn merge_done_ends_the_pr_lifecycle_to_late_verdicts_and_readys() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let mut s = State::default();
        s.apply(&role("agent:h/s/lead", Level::DomainLead));
        s.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, sha));
        s.apply(&verdict_by(
            "agent:h/s/lead",
            crate::event::Verdict::Ready,
            sha,
        ));
        // These are written before the merge but applied only after it, as spooled events can be.
        let late_verdict = verdict_by("agent:h/s/lead", crate::event::Verdict::Changes, sha);
        let late_ready = ready_by("agent:h/s/other", "o/r", 7, sha);
        s.apply(
            &agent_ev(Known::MergeDone(MergeDone {
                repo: "o/r".into(),
                pr: 7,
                sha: sha.into(),
                commit: Some("m1".into()),
                skip_review: None,
            }))
            .into_event(),
        );
        assert!(matches!(
            s.prs["o/r#7"],
            crate::pr_lifecycle::PrLifecycle::Ended(_)
        ));
        // Spooled events written before the merge but folded after it must not reopen the
        // lifecycle: the verdict slot and implementer binding stay spent.
        s.apply(&late_verdict);
        s.apply(&late_ready);
        assert!(
            matches!(s.prs["o/r#7"], crate::pr_lifecycle::PrLifecycle::Ended(_)),
            "a late verdict resurrected the lifecycle"
        );
        assert_eq!(s.implementer_of("o/r", 7), None);
    }

    /// #2725: `merge` writes the title of a PR no tick saw as a `pr.state` beside its
    /// `merge.done`. The merge is over by then: nothing but the observation itself changes, so
    /// no lifecycle, task, tell or card moves a second time.
    #[test]
    fn a_title_written_beside_merge_done_moves_nothing_a_second_time() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let lead = "agent:h/s/lead";
        let mut s = State::default();
        s.apply(&role(lead, Level::DomainLead));
        s.apply(&ready_by("agent:h/s/dv-7", "o/r", 7, sha));
        s.apply(&verdict_by(lead, crate::event::Verdict::Ready, sha));
        // The task of its implementer, and an open card about the PR.
        let worker = "agent:h/s/dv-7";
        for (ty, data) in [
            ("task.created", serde_json::json!({"title": "a task"})),
            ("task.assigned", serde_json::json!({"agent": worker})),
            (
                "ask.raised",
                serde_json::json!({"question": "Merge o/r#7?", "options": ["yes", "no"]}),
            ),
        ] {
            let body = serde_json::from_value(serde_json::json!({"type": ty, "data": data}));
            s.apply(&agent_ev(body.unwrap()).task("task:r/1").into_event());
        }
        assert_eq!((s.tasks.len(), s.asks.len()), (1, 1));
        let done = agent_ev(Known::MergeDone(MergeDone {
            repo: "o/r".into(),
            pr: 7,
            sha: sha.into(),
            commit: Some("m1".into()),
            skip_review: None,
        }))
        .into_event();
        s.apply(&done);
        let rest = |s: &State| {
            let mut v = serde_json::to_value(s).unwrap();
            for own in ["pr_states", "last"] {
                v.as_object_mut().unwrap().remove(own);
            }
            v
        };
        let before = rest(&s);
        let mut title = agent_ev(Known::PrState(PrState {
            repo: "o/r".into(),
            pr: 7,
            state: crate::event::PrPhase::Merged,
            head: Some(sha.into()),
            checks: None,
            review: None,
            mergeable: None,
            ci: None,
            title: crate::event::ForgeTitle::said("A title"),
        }))
        .into_event();
        title.ts = done.ts;
        s.apply(&title);
        assert!(s.pr_states.contains_key("o/r#7"));
        assert_eq!(rest(&s), before);
    }

    const OLD: &str = "agent:h/s/old";
    const NEW: &str = "agent:h/s/new";
    const LEAD: &str = "agent:h/s/lead";
    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const SHA_C: &str = "cccccccccccccccccccccccccccccccccccccccc";
    const T: &str = "task:r/1";

    fn min(m: i64) -> DateTime<Utc> {
        "2026-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap() + chrono::Duration::minutes(m)
    }

    /// `body` by `actor` at minute `m`, about the task `T`.
    fn on(m: i64, actor: &str, body: Known) -> Event {
        let mut e = from(actor, body).task(T);
        if actor.starts_with("human:") {
            e.actor.kind = ActorKind::Human;
        }
        e.ts = min(m);
        e.into_event()
    }

    fn told(m: i64, who: &str, sha: &str) -> Event {
        let mut e = ready_by(who, "o/r", 7, sha);
        e.ts = min(m);
        e
    }

    fn up(m: i64, who: &str) -> Event {
        on(
            m,
            "host:h",
            Known::AgentUp(AgentUp {
                agent: who.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Working,
                pane: Some(format!("w:{who}")),
            }),
        )
    }

    fn down(m: i64, who: &str) -> Event {
        on(
            m,
            "host:h",
            Known::AgentDown(AgentDown {
                agent: who.into(),
                reason: None,
                session: None,
            }),
        )
    }

    fn assign(m: i64, by: &str, to: &str) -> Event {
        let given = TaskAssigned {
            agent: to.into(),
            lead: None,
            expect: None,
        };
        on(m, by, Known::TaskAssigned(given))
    }

    fn release(m: i64, by: &str) -> Event {
        on(
            m,
            by,
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        )
    }

    std::thread_local! {
        /// Whether `left_behind`'s release is followed by the give-back (#2576).
        static GIVEN_BACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// `old` owned the task, told READY and went down at minute 10; the lead released the task.
    fn left_behind() -> Vec<Event> {
        let mut lead = role(LEAD, Level::DomainLead);
        lead.ts = min(0);
        let mut log = vec![
            lead,
            up(0, LEAD),
            up(0, OLD),
            assign(1, LEAD, OLD),
            told(5, OLD, SHA_A),
            down(10, OLD),
            release(12, LEAD),
            up(13, NEW),
        ];
        if GIVEN_BACK.get() {
            let back = TaskStateChanged {
                state: TaskState::Submitted,
                reason: None,
            };
            log.insert(7, on(12, "host:h", Known::TaskState(back)));
        }
        log
    }

    fn folded(more: &[Event]) -> State {
        let mut all = left_behind();
        all.extend_from_slice(more);
        in_order(all)
    }

    /// Folds `events` with ids in their order: a presence refuses an older session's id.
    fn in_order(mut events: Vec<Event>) -> State {
        for (i, e) in events.iter_mut().enumerate() {
            e.id = format!("{i:026}");
        }
        // The give-back names the assignment it ends, the log's first.
        let first = (events.iter())
            .find(|e| matches!(e.body, Body::Known(Known::TaskAssigned(_))))
            .map(|e| e.id.clone());
        for e in &mut events {
            if matches!(&e.body, Body::Known(Known::TaskState(d)) if d.state == TaskState::Submitted)
            {
                e.re = first.clone();
            }
        }
        State::fold(&events)
    }

    fn lifecycle(s: &State) -> (&str, &str) {
        let open = s.open_pr("o/r", 7).unwrap();
        let ready = open.ready.as_ref().unwrap();
        (open.implementer.as_deref().unwrap(), &ready.sha)
    }

    /// #1586, the steps of the issue: the first READY comes before the assignment and does not
    /// move the PR, the second one does.
    #[test]
    fn a_ready_takes_a_gone_implementers_pr_over_once_its_task_was_given() {
        let first = told(30, NEW, SHA_B);
        let s = folded(std::slice::from_ref(&first));
        assert_eq!(lifecycle(&s), (OLD, SHA_A));
        let s = folded(&[first.clone(), assign(31, LEAD, NEW)]);
        assert_eq!(lifecycle(&s), (OLD, SHA_A), "it was written before");
        let s = folded(&[first, assign(31, LEAD, NEW), told(32, NEW, SHA_B)]);
        assert_eq!(lifecycle(&s), (NEW, SHA_B));
        let open = s.open_pr("o/r", 7).unwrap();
        assert_eq!(open.implementer_predecessors, [OLD]);
        assert!(
            matches!(&open.review, crate::pr_lifecycle::ReviewState::Due { sha, worker, .. }
                if sha == SHA_B && worker == NEW),
            "{:?}",
            open.review
        );
        for writer in [NEW, OLD] {
            let mut v = ready_verdict(SHA_B);
            (v.repo, v.pr) = ("o/r".into(), 7);
            assert!(s.verdict_refused(writer, &v, min(40)).is_some(), "{writer}");
        }
    }

    #[test]
    fn a_takeover_folds_the_same_in_every_order() {
        let (given, ready) = (assign(31, LEAD, NEW), told(32, NEW, SHA_B));
        let moved = folded(&[given.clone(), ready.clone()]);
        assert_eq!(lifecycle(&moved), (NEW, SHA_B));
        let swapped = folded(&[ready.clone(), given.clone()]);
        assert_eq!(swapped.prs, moved.prs);
        // The down reaches the log last.
        let mut late = left_behind();
        let gone = late.remove(5);
        late.extend([given, ready, gone]);
        assert_eq!(lifecycle(&in_order(late)), (NEW, SHA_B));
    }

    #[test]
    fn a_person_the_root_or_a_spawn_a_lead_asked_for_gives_the_task_too() {
        let ready = || told(32, NEW, SHA_B);
        let s = folded(&[assign(31, "human:board", NEW), ready()]);
        assert_eq!(lifecycle(&s), (NEW, SHA_B), "a person");
        for (by, moves) in [(LEAD, true), ("human:board", true), ("agent:h/s/dv", false)] {
            let mut asked = spawn_req_ev(NEW, None);
            asked.actor.id = by.into();
            asked.ts = min(14);
            let s = folded(&[asked, assign(31, "host:h", NEW), ready()]);
            assert_eq!(lifecycle(&s).0, if moves { NEW } else { OLD }, "{by}");
        }
    }

    /// The PR in the log that has a READY of two workers: both are up, and the second only
    /// passes the first one's on.
    #[test]
    fn a_ready_passed_on_does_not_take_the_pr() {
        let s = in_order(vec![
            up(0, OLD),
            up(0, NEW),
            assign(1, OLD, OLD),
            told(5, OLD, SHA_A),
            told(6, NEW, SHA_A),
        ]);
        assert_eq!(lifecycle(&s), (OLD, SHA_A));
        let note = s.ready_note("o/r", 7, NEW, min(6)).unwrap();
        assert!(
            note.contains("is not gone") && note.contains("you own no task"),
            "{note}"
        );
    }

    /// Each condition alone keeps the PR where it is, and the note names that one only.
    #[test]
    fn a_ready_without_the_whole_proof_moves_nothing_and_is_told_what_is_missing() {
        let gaps = [
            "you own no task",
            "yourself",
            "after you were given",
            "is not gone",
            "min only",
        ];
        let judge = |more: &[Event], at: i64, gap: &str| {
            let mut all = more.to_vec();
            all.push(told(at, NEW, SHA_B));
            let s = folded(&all);
            assert_eq!(lifecycle(&s), (OLD, SHA_A), "{gap}");
            let note = s.ready_note("o/r", 7, NEW, min(at)).expect(gap);
            for g in gaps {
                assert_eq!(note.contains(g), g == gap, "{g}: {note}");
            }
        };
        judge(&[], 30, "you own no task");
        judge(&[assign(31, NEW, NEW)], 32, "yourself");
        judge(&[assign(31, LEAD, NEW)], 30, "after you were given");
        judge(&[assign(14, LEAD, NEW)], 19, "min only");
        judge(&[assign(14, LEAD, NEW), up(25, OLD)], 32, "is not gone");
        // The boundary: gone after ten minutes, not before.
        let s = folded(&[assign(14, LEAD, NEW), told(20, NEW, SHA_B)]);
        assert_eq!(lifecycle(&s), (NEW, SHA_B));
        assert_eq!(
            s.ready_note("o/r", 7, NEW, min(21)),
            None,
            "it is its own now"
        );
    }

    /// A day after its down the log forgets an agent. A READY written then still counts; one
    /// written while it was up does not become proof by that.
    #[test]
    fn a_forgotten_down_counts_for_a_ready_of_today_only() {
        const DAY: i64 = 24 * 60;
        let s = folded(&[assign(DAY + 60, LEAD, NEW), told(DAY + 61, NEW, SHA_B)]);
        assert_eq!(s.agents.away_since(OLD), None);
        assert_eq!(lifecycle(&s), (NEW, SHA_B));

        let stale = |last: Event| {
            folded(&[
                up(13, OLD),
                assign(14, LEAD, NEW),
                told(20, NEW, SHA_B),
                down(60, OLD),
                last,
            ])
        };
        let s = stale(down(60 + DAY + 1, "agent:h/s/other"));
        assert_eq!(lifecycle(&s), (OLD, SHA_A), "it was up at that READY");
        let s = stale(told(60 + DAY + 1, NEW, SHA_B));
        assert_eq!(lifecycle(&s), (NEW, SHA_B));

        // An implementer this hub never saw up: nothing shows that it ended.
        let mut unseen = left_behind();
        unseen.retain(|e| !matches!(&e.body, Body::Known(Known::AgentUp(d)) if d.agent == OLD));
        unseen.extend([assign(31, LEAD, NEW), told(32, NEW, SHA_B)]);
        let s = in_order(unseen);
        assert_eq!(lifecycle(&s), (OLD, SHA_A));
        let note = s.ready_note("o/r", 7, NEW, min(33)).unwrap();
        assert!(note.contains("nothing in the log shows"), "{note}");
    }

    #[test]
    fn a_retired_implementer_is_gone_at_once() {
        let asked: RetireRequested =
            serde_json::from_value(serde_json::json!({"agent": OLD, "host": "h"})).unwrap();
        let ask = on(13, LEAD, Known::RetireRequested(asked));
        let result = RetireResult::new(OLD.into(), RetireOutcome::Retired, "gone".into());
        let mut s = in_order(left_behind());
        s.apply(&ask);
        let mut answer = on(14, "host:h", Known::RetireResult(result));
        answer.re = Some(ask.id.clone());
        s.apply(&answer);
        s.apply(&assign(15, LEAD, NEW));
        // Four minutes after its down.
        s.apply(&told(16, NEW, SHA_B));
        assert_eq!(lifecycle(&s), (NEW, SHA_B));
    }

    /// What the note says to do about a task the agent took itself works.
    #[test]
    fn a_task_taken_and_then_given_counts() {
        let own = [assign(20, NEW, NEW), told(30, NEW, SHA_B)];
        assert_eq!(lifecycle(&folded(&own)), (OLD, SHA_A));
        let mut fixed = own.to_vec();
        fixed.extend([
            release(31, NEW),
            assign(32, LEAD, NEW),
            told(33, NEW, SHA_B),
        ]);
        assert_eq!(lifecycle(&folded(&fixed)), (NEW, SHA_B));
    }

    #[test]
    fn a_late_ready_of_the_old_implementer_moves_nothing() {
        let moved = [assign(31, LEAD, NEW), told(32, NEW, SHA_B)];
        for (m, what) in [(9, "written before it went"), (50, "after it came back")] {
            let mut all = moved.to_vec();
            if m == 50 {
                all.push(up(49, OLD));
            }
            all.push(told(m, OLD, SHA_C));
            let s = folded(&all);
            assert_eq!(lifecycle(&s), (NEW, SHA_B), "{what}");
            let note = s.ready_note("o/r", 7, OLD, min(51)).unwrap();
            assert!(note.contains("took the PR over from you"), "{note}");
        }
    }

    #[test]
    fn who_only_passes_on_or_reviews_gets_no_note_and_takes_nothing() {
        let s = folded(&[]);
        assert_eq!(s.ready_note("o/r", 7, LEAD, min(30)), None, "a lead");
        assert_eq!(s.ready_note("o/r", 7, OLD, min(30)), None, "its own");
        assert_eq!(
            s.ready_note("o/r", 8, NEW, min(30)),
            None,
            "nobody's PR yet"
        );
        let named = Known::ReviewerNamed(ReviewerNamed {
            repo: "o/r".into(),
            pr: 7,
            reviewer: NEW.into(),
        });
        let s = folded(&[
            on(20, LEAD, named),
            assign(31, LEAD, NEW),
            told(32, NEW, SHA_B),
        ]);
        assert_eq!(
            lifecycle(&s),
            (OLD, SHA_A),
            "the named reviewer's READY is its word on it"
        );
        assert_eq!(s.ready_note("o/r", 7, NEW, min(33)), None);
    }

    /// The takeovers above again, with the released task given back to the queue (#2576). Not
    /// the old state's: none from before `Task.before` holds a task given back.
    #[test]
    fn a_takeover_is_the_same_once_the_task_was_given_back() {
        GIVEN_BACK.set(true);
        assert_eq!(folded(&[]).tasks[T].state(), TaskState::Submitted);
        a_ready_takes_a_gone_implementers_pr_over_once_its_task_was_given();
        a_takeover_folds_the_same_in_every_order();
        a_person_the_root_or_a_spawn_a_lead_asked_for_gives_the_task_too();
        a_ready_without_the_whole_proof_moves_nothing_and_is_told_what_is_missing();
        a_forgotten_down_counts_for_a_ready_of_today_only();
        a_retired_implementer_is_gone_at_once();
        a_task_taken_and_then_given_counts();
        a_late_ready_of_the_old_implementer_moves_nothing();
        who_only_passes_on_or_reviews_gets_no_note_and_takes_nothing();
    }

    /// Given back and taken again by the same agent, it is not taken over from itself; and one
    /// that already delivered may take it again, as before the give-back (#2576).
    #[test]
    fn who_gave_a_task_back_may_take_it_again() {
        let mut worker = role(NEW, Level::Implementer);
        worker.ts = min(0);
        let back = TaskStateChanged {
            state: TaskState::Submitted,
            reason: None,
        };
        let mut log = vec![
            worker,
            up(0, NEW),
            assign(1, NEW, NEW),
            told(5, NEW, SHA_A),
            release(12, NEW),
            on(12, NEW, Known::TaskState(back)),
        ];
        let s = in_order(log.clone());
        assert_eq!(s.tasks[T].state(), TaskState::Submitted);
        assert_eq!(s.refuses_assignment(NEW, T, NEW), None);
        assert!(s.refuses_assignment(NEW, "task:r/2", NEW).is_some());
        log.push(assign(13, NEW, NEW));
        let s = in_order(log);
        assert_eq!(s.tasks[T].owner(), Some(NEW));
        assert_eq!(s.tasks[T].before, None);
    }

    /// A state written before `Task.before` loads, and what it folds next is right.
    #[test]
    fn a_state_from_before_the_field_loads_and_folds_on() {
        let mut v = serde_json::to_value(folded(&[])).unwrap();
        v["tasks"][T].as_object_mut().unwrap().remove("before");
        let mut s: State = serde_json::from_value(v).unwrap();
        assert_eq!(s.tasks[T].before, None);
        s.apply(&assign(31, LEAD, NEW));
        s.apply(&told(32, NEW, SHA_B));
        assert_eq!(lifecycle(&s), (NEW, SHA_B));
        let again: State = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
        assert_eq!(again.tasks[T].before, s.tasks[T].before);
    }

    /// #1611: an old READY named `<project>/<issue>#<pr>`. Its record is the PR's own, so the
    /// observation that the PR ended closes it.
    #[test]
    fn a_ready_that_names_a_task_for_the_repository_opens_the_workers_own_pr() {
        const DV: &str = "agent:h/s/dv-7";
        let told = |slug: &str| ready_by(DV, slug, 7, SHA_A);
        let mut s = State::fold(&[prior_spawn_req_ev(DV), told("r/1541")]);
        assert_eq!(s.prs.keys().collect::<Vec<_>>(), ["o/r#7"]);
        assert_eq!(s.implementer_of("o/r", 7), Some(DV));
        let mut merged = pr_state_at(7, PrPhase::Merged, 60);
        merged.ts += chrono::Duration::minutes(1);
        s.apply(&merged);
        assert!(s.open_pr("o/r", 7).is_none(), "{:?}", s.prs);
        // Another repository stays what the READY says, and so does a task of an unknown worker.
        for (slug, spawned) in [("other/1541", true), ("r/lib", true), ("r/1541", false)] {
            let log = [prior_spawn_req_ev(DV), told(slug)];
            let s = State::fold(&log[usize::from(!spawned)..]);
            assert_eq!(s.prs.keys().collect::<Vec<_>>(), [&format!("{slug}#7")]);
        }
    }
}
