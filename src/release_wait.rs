//! An agent whose own pull request is open and waits for others alone (#3185): what the state shows
//! of the four conditions on which it may be let go. The operator said yes to these and to no more.
//! `retire::open_pr` proves the rest at the worktree and at GitHub. What the state does not know
//! is a condition that is missing.

use crate::agent_id::short;
use crate::event::PrChecks;
use crate::pr_lifecycle::{OpenPr, PrLifecycle, ToldSince, VerdictState, same_sha};
use crate::state::{RecordKind, State, Task, record_of};

/// The pull request the agent leaves open, and the task from which another one takes it up.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Waits {
    pub repo: String,
    pub pr: u64,
    /// The head of the author's READY.
    pub sha: String,
    pub task: String,
    /// What the task waits for, in the words of its blocker or of the task before it.
    pub on: String,
}

impl std::fmt::Display for Waits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "its pull request {}#{} stays open at {}, and {} takes it up, which waits for: {}",
            self.repo, self.pr, self.sha, self.task, self.on
        )
    }
}

/// The open tasks whose link is the pull request `<repo>#<pr>`. A number in a title is no link.
pub(crate) fn naming<'a>(
    s: &'a State,
    repo: &'a str,
    pr: u64,
) -> impl Iterator<Item = (&'a String, &'a Task)> {
    let connected = s.connected_repos();
    s.tasks.iter().filter(move |(id, t)| {
        !t.state().is_terminal()
            && record_of(id, t.url.as_deref(), &connected).is_some_and(|r| {
                r.kind == RecordKind::Pull && r.n == pr && r.repo.eq_ignore_ascii_case(repo)
            })
    })
}

/// The pull request `id` waits with and the task that keeps it in mind, when the state shows
/// that nothing is left for `id` to do on it. `Err`: each condition that is missing, with what
/// meets it. An unread message is `idle::ended_keeps`' to add, which knows the time.
pub(crate) fn shown(s: &State, id: &str) -> Result<Waits, Vec<String>> {
    let one = |why: &str| Err(vec![why.to_string()]);
    let Some(sp) = crate::state::find_spawn(s, id).filter(|sp| !sp.adopted) else {
        return one("the fleet did not start it");
    };
    if sp.request.in_place || crate::state::borrowed(s, sp) || s.reviewer_record(sp) {
        return one("it has no worktree of its own that the pull request was made in");
    }
    let mut own = s.prs.iter().filter_map(|(key, pr)| match pr {
        PrLifecycle::Open(o) if o.implementer.as_deref() == Some(id) => Some((key, o)),
        _ => None,
    });
    let Some((key, open)) = own.next() else {
        return one("no READY of it for an open pull request is known");
    };
    if own.next().is_some() {
        return one("it has more than one open pull request");
    }
    let named = key
        .rsplit_once('#')
        .and_then(|(r, n)| Some((r, n.parse().ok()?)));
    let Some((repo, pr)) = named.filter(|(r, _)| r.eq_ignore_ascii_case(&sp.request.repo)) else {
        return one("its pull request is not in the repository it was started for");
    };
    let mut missing = Vec::new();
    let sha = match said_ready(s, id, key, open) {
        Ok(sha) => sha,
        Err(why) => {
            missing.push(why);
            String::new()
        }
    };
    let task = match kept_in_mind(s, repo, pr) {
        Ok(found) => Some(found),
        Err(why) => {
            missing.push(why);
            None
        }
    };
    // What else it held and nobody has would be forgotten with it.
    let but = task.as_ref().map(|(t, _)| t.as_str());
    for other in s.nobodys(id) {
        if Some(other) != but && !naming(s, repo, pr).any(|(t, _)| t == other) {
            missing.push(format!(
                "{other}, which it held too, is nobody's: agent-fleet task add {other} --to <agent>"
            ));
        }
    }
    let asked = |o: &&crate::state::Owed| (o.from == id || o.to == id) && s.still_owed(o);
    if s.waiting.contains_key(id) || s.owed.values().any(|o| asked(&o)) {
        missing.push("a question from it or to it has no answer yet".into());
    }
    match task {
        Some((task, on)) if missing.is_empty() => Ok(Waits {
            repo: repo.into(),
            pr,
            sha,
            task,
            on,
        }),
        _ => Err(missing),
    }
}

/// The head of the author's READY, if nobody asked for more after it.
fn said_ready(s: &State, id: &str, key: &str, open: &OpenPr) -> Result<String, String> {
    let again = format!(
        "{} says it again: agent-fleet tell <lead> READY {key} \"<the full head sha>\"",
        short(id)
    );
    let ready = (open.ready.as_ref()).filter(|r| r.worker == id && r.sha.len() == 40);
    let Some(ready) = ready else {
        return Err(format!("its READY names no full head sha; {again}"));
    };
    if let VerdictState::Changes { sha, .. } = &open.verdict
        && (same_sha(sha, &ready.sha) || open.open_changes().iter().any(|(_, at)| *at > ready.at))
    {
        return Err(format!(
            "CHANGES stand on {key}; once they are met, {again}"
        ));
    }
    match ready.told {
        Some(ToldSince::Nothing) => {}
        Some(ToldSince::Changes(at)) => {
            return Err(format!(
                "a CHANGES, FIX or REVIEW was told to it at {}, after its READY; {again}",
                at.format("%-d %b %H:%MZ")
            ));
        }
        None => {
            return Err(format!(
                "whether CHANGES came after its READY is not known; {again}"
            ));
        }
    }
    if let Some(seen) = s.pr_states.get(key).map(|o| &o.state) {
        if seen.review.as_deref() == Some("changes_requested") {
            return Err(format!(
                "a review on {key} asks for changes; once met, {again}"
            ));
        }
        let here = seen
            .head
            .as_deref()
            .is_some_and(|h| same_sha(h, &ready.sha));
        if here && seen.checks == Some(PrChecks::Fail) {
            let (repo, pr) = key.rsplit_once('#').unwrap_or((key, ""));
            return Err(format!(
                "a check is red at its head: gh pr checks {pr} -R {repo} names it"
            ));
        }
    }
    Ok(ready.sha.clone())
}

/// The open task nobody holds whose link is the pull request and that waits for something named,
/// so that the pull request is not forgotten; and what it waits for.
fn kept_in_mind(s: &State, repo: &str, pr: u64) -> Result<(String, String), String> {
    let mut why = format!(
        "no open task links {repo}#{pr}: agent-fleet task add <task> --queued --url \
         https://github.com/{repo}/pull/{pr} --title \"<what is left>\", then agent-fleet block \
         <task> \"<what it waits for>\""
    );
    for (id, t) in naming(s, repo, pr) {
        if let Some(owner) = t.owner() {
            why = format!(
                "{id}, which links {repo}#{pr}, is held by {}: agent-fleet task rm {id} --release",
                short(owner)
            );
            continue;
        }
        match s.why_blocked_said(id, t).filter(|on| !on.trim().is_empty()) {
            Some(on) => return Ok((id.clone(), on)),
            None => {
                why = format!(
                    "{id} does not say what {repo}#{pr} waits for: agent-fleet block {id} \
                     \"<what it waits for>\""
                );
            }
        }
    }
    Err(why)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::event::{Event, Known, Level};
    use chrono::{DateTime, Duration, Utc};
    use serde_json::json;

    pub(crate) const ID: &str = "agent:h/s/t-1";
    pub(crate) const LEAD: &str = "agent:h/s/lead";
    const ROOT: &str = "agent:h/s/root";
    pub(crate) const TASK: &str = "task:r/7-release";
    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    pub(crate) fn ev(
        min: i64,
        by: &str,
        task: Option<&str>,
        ty: &str,
        data: serde_json::Value,
    ) -> Event {
        let kind = match by.split(':').next() {
            Some("host") => crate::event::ActorKind::Host,
            _ => crate::event::ActorKind::Agent,
        };
        let by = crate::event::Actor {
            kind,
            id: by.into(),
        };
        let body: Known = serde_json::from_value(json!({ "type": ty, "data": data })).unwrap();
        let mut e = crate::event::Envelope::new(by, "r", body).into_event();
        e.task = task.map(Into::into);
        e.ts = Utc::now() - Duration::hours(2) + Duration::minutes(min);
        e
    }

    pub(crate) fn tell(min: i64, by: &str, to: &str, kind: &str, text: &str) -> Event {
        let data = json!({ "to": to, "kind": kind, "ref": "o/r#7", "text": text });
        ev(min, by, None, "msg.sent", data)
    }

    pub(crate) fn blocked(min: i64, task: &str) -> Event {
        let what = json!({ "what": "every host runs 0.1.14" });
        ev(min, LEAD, Some(task), "blocker.raised", what)
    }

    /// What lets `ID` go at `sha`: its READY, its task given back, and a task that names the pull
    /// request and what it waits for.
    pub(crate) fn log(sha: &str) -> Vec<Event> {
        let role = |id: &str, level, lead: Option<&str>| {
            let data = json!({ "agent": id, "level": level, "lead": lead });
            ev(0, "human:op", None, "agent.role", data)
        };
        let pull = json!({ "title": "last steps", "url": "https://github.com/o/r/pull/7" });
        vec![
            role(ROOT, Level::RootCoordinator, None),
            role(LEAD, Level::DomainLead, Some(ROOT)),
            role(ID, Level::Implementer, Some(LEAD)),
            ev(
                1,
                LEAD,
                Some("task:r/1"),
                "task.assigned",
                json!({ "agent": ID }),
            ),
            tell(10, ID, LEAD, "READY", &format!("Head {sha}.")),
            ev(20, ID, Some("task:r/1"), "task.unassigned", json!({})),
            ev(
                21,
                ROOT,
                Some("task:r/1"),
                "task.assigned",
                json!({ "agent": ROOT }),
            ),
            ev(22, LEAD, Some(TASK), "task.created", pull),
            blocked(23, TASK),
        ]
    }

    pub(crate) fn fold(mut s: State, log: &[Event]) -> State {
        for e in log {
            s.apply(e);
        }
        s
    }

    fn agent(since: DateTime<Utc>) -> crate::state::Agent {
        let mut a = crate::spawn::tests::live_agent();
        (a.state, a.since, a.worked) = (crate::event::AgentState::Idle, since, None);
        a
    }

    /// `ID`, its lead and the coordinator up, `ID` with a spawn record of `o/r`.
    pub(crate) fn up() -> State {
        let mut s = State::default();
        for id in [ID, LEAD, ROOT] {
            let since = Utc::now() - Duration::minutes(30);
            s.agents.insert(id.into(), agent(since));
        }
        let request = serde_json::from_value(json!({
            "name": "t-1", "agent": ID, "host": "h", "session": "s", "repo": "o/r",
            "branch": "feat", "profile": "p", "brief": "x", "why": "t", "lead": LEAD
        }));
        let at = Utc::now() - Duration::hours(3);
        let sp = crate::state::Spawn::requested(request.unwrap(), LEAD.into(), "r".into(), at);
        s.spawns.insert("e1".into(), sp);
        s
    }

    fn waiting() -> State {
        fold(up(), &log(SHA))
    }

    /// What a lead's `retire` and the cleanup by itself say of it, which must agree.
    fn kept(s: &State) -> Option<String> {
        let now = Utc::now();
        let by_lead = crate::idle::cleanup_missing(s, ID, LEAD, now);
        let alone = crate::idle::ended_keeps(s, ID, &s.agents[ID], now, None);
        let ended = crate::work_ended::ended(s, ID, false);
        let goes = alone.is_empty() && ended.is_ok();
        assert_eq!(by_lead.is_empty(), goes, "{by_lead:?} {alone:?} {ended:?}");
        (!goes).then(|| by_lead.join("; "))
    }

    fn check(phase: &str, head: &str, checks: &str, review: &str) -> Event {
        let data = json!({
            "repo": "o/r", "pr": 7, "state": phase, "head": head, "checks": checks,
            "review": review
        });
        ev(30, "host:h", None, "pr.state", data)
    }

    fn verdict(min: i64, sha: &str) -> Event {
        let data = json!({ "repo": "o/r", "pr": 7, "sha": sha, "verdict": "changes" });
        ev(min, LEAD, None, "review.verdict", data)
    }

    #[test]
    fn an_agent_whose_pull_request_only_waits_may_go() {
        let s = waiting();
        assert_eq!(kept(&s), None);
        let waits = shown(&s, ID).unwrap();
        assert_eq!(
            (waits.pr, waits.sha.as_str(), waits.task.as_str()),
            (7, SHA, TASK)
        );
        let said = waits.to_string();
        assert!(said.contains("o/r#7") && said.contains(TASK), "{said}");
        assert!(said.contains("every host runs 0.1.14"), "{said}");
        // A check that passed, or one that is red at an older head, is no word against it.
        let old = "f".repeat(40);
        for seen in [
            check("open", SHA, "pass", ""),
            check("open", &old, "fail", ""),
        ] {
            assert_eq!(kept(&fold(waiting(), &[seen])), None);
        }
    }

    /// The cleanup by itself takes it too when the task of the pull request is the very one it
    /// gave back; another one it held that nobody has keeps it.
    #[test]
    fn the_task_it_gave_back_may_be_the_one_that_keeps_the_pull_request_in_mind() {
        let given = |task: &str| {
            let held = json!({ "agent": ID });
            [
                ev(24, LEAD, Some(task), "task.assigned", held),
                ev(25, ID, Some(task), "task.unassigned", json!({})),
            ]
        };
        let s = fold(waiting(), &given(TASK));
        assert_eq!(kept(&s), None);
        let s = fold(s, &given("task:r/9"));
        let why = kept(&s).expect("kept");
        assert!(
            why.contains("task:r/9, which it held too, is nobody's"),
            "{why}"
        );
    }

    #[test]
    fn a_ready_that_does_not_stand_keeps_it() {
        let other = "f".repeat(40);
        let told = |kind| tell(40, LEAD, ID, kind, "one more thing");
        let peer = |kind| tell(40, "agent:h/s/peer", ID, kind, "look at this");
        for (more, says) in [
            (verdict(40, SHA), "CHANGES stand"),
            (verdict(40, &other), "CHANGES stand"),
            (told("CHANGES"), "a CHANGES, FIX or REVIEW was told"),
            (told("FIX"), "a CHANGES, FIX or REVIEW was told"),
            (peer("CHANGES"), "a CHANGES, FIX or REVIEW was told"),
            (peer("REVIEW"), "a CHANGES, FIX or REVIEW was told"),
            (check("open", SHA, "fail", ""), "a check is red"),
            (
                check("open", SHA, "pass", "changes_requested"),
                "asks for changes",
            ),
        ] {
            let s = fold(waiting(), std::slice::from_ref(&more));
            let missing = shown(&s, ID).expect_err("kept").join("; ");
            assert!(missing.contains(says), "{missing}");
            assert!(kept(&s).is_some(), "{more:?}");
        }
        // Its next READY answers them.
        let again = tell(50, ID, LEAD, "READY", &format!("Head {SHA}."));
        assert!(shown(&fold(waiting(), &[told("CHANGES"), again]), ID).is_ok());
        // No READY at all, or one that names no full sha.
        for ready in [None, Some(tell(10, ID, LEAD, "READY", "done, look"))] {
            let mut log = log(SHA);
            log.retain(|e| !matches!(&e.body, crate::event::Body::Known(Known::MsgSent(_))));
            log.extend(ready);
            let missing = shown(&fold(up(), &log), ID).expect_err("kept").join("; ");
            assert!(missing.contains("READY"), "{missing}");
        }
    }

    /// A state from before the field cannot know whether CHANGES came: that is no "none came".
    #[test]
    fn an_old_snapshot_loads_and_its_ready_counts_as_unknown() {
        let s = waiting();
        let mut old = serde_json::to_value(&s).unwrap();
        let ready = old.pointer_mut("/prs/o~1r#7").expect("the pull request");
        fn drop_told(v: &mut serde_json::Value) -> usize {
            match v {
                serde_json::Value::Object(m) => {
                    let here = usize::from(m.contains_key("worker") && m.remove("told").is_some());
                    here + m.values_mut().map(drop_told).sum::<usize>()
                }
                _ => 0,
            }
        }
        assert_eq!(drop_told(ready), 1);
        let old: State = serde_json::from_value(old).unwrap();
        let why = kept(&old).expect("kept");
        assert!(why.contains("is not known"), "{why}");
        let back: State = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
        assert_eq!(kept(&back), None);
    }

    #[test]
    fn without_a_free_task_that_names_it_and_says_what_it_waits_for_it_stays() {
        let without = |drop: &str| {
            let mut log = log(SHA);
            log.retain(|e| match &e.body {
                crate::event::Body::Known(k) => k.type_name() != drop,
                _ => true,
            });
            log
        };
        let titled = json!({ "title": "WAITS for 0.1.14: merge o/r#7" });
        let mut only_a_title = without("task.created");
        only_a_title.push(ev(22, LEAD, Some(TASK), "task.created", titled));
        only_a_title.push(blocked(23, TASK));
        let mut held = log(SHA);
        held.push(ev(
            30,
            LEAD,
            Some(TASK),
            "task.assigned",
            json!({ "agent": LEAD }),
        ));
        let mut resolved = log(SHA);
        let blocker = resolved.last().unwrap().id.clone();
        let mut end = ev(30, LEAD, Some(TASK), "blocker.resolved", json!({}));
        end.re = Some(blocker);
        resolved.push(end);
        let mut done = log(SHA);
        done.push(ev(
            30,
            LEAD,
            Some(TASK),
            "task.state",
            json!({ "state": "canceled" }),
        ));
        for (log, says) in [
            (without("task.created"), "no open task links o/r#7"),
            (only_a_title, "no open task links o/r#7"),
            (done, "no open task links o/r#7"),
            (held, "is held by"),
            (
                without("blocker.raised"),
                "does not say what o/r#7 waits for",
            ),
            (resolved, "does not say what o/r#7 waits for"),
        ] {
            let why = kept(&fold(up(), &log)).expect("kept");
            assert!(why.contains(says), "{why}");
        }
        // A task before it says it as well, until that one ends.
        let mut dep = without("blocker.raised");
        let title = json!({ "title": "the release" });
        dep.push(ev(24, LEAD, Some("task:r/rel"), "task.created", title));
        dep.push(ev(
            25,
            LEAD,
            Some(TASK),
            "task.dep.added",
            json!({ "on": "task:r/rel" }),
        ));
        let s = fold(up(), &dep);
        assert_eq!(kept(&s), None);
        assert!(shown(&s, ID).unwrap().on.contains("the release"));
    }

    #[test]
    fn what_it_still_owes_or_waits_to_hear_keeps_it() {
        let question = tell(40, ID, LEAD, "QUESTION", "which one?");
        let task = ev(
            40,
            LEAD,
            Some("task:r/5"),
            "task.assigned",
            json!({ "agent": ID }),
        );
        let unread = tell(40, LEAD, ID, "INFO", "for later");
        let card = json!({ "question": "a or b?", "options": ["a", "b"] });
        let card = ev(40, ID, None, "ask.raised", card);
        for (more, says) in [
            (question, "has no answer yet"),
            (task, "1 open task(s)"),
            (unread, "a message to it is unread"),
            (card, "an ask of its is open"),
        ] {
            let s = fold(waiting(), std::slice::from_ref(&more));
            let why = kept(&s).expect("kept");
            assert!(why.contains(says), "{says}: {why}");
        }
    }

    #[test]
    fn a_second_open_pull_request_keeps_it() {
        let mut second = tell(12, ID, LEAD, "READY", &format!("Head {SHA}."));
        if let crate::event::Body::Known(Known::MsgSent(m)) = &mut second.body {
            m.reference = "o/r#8".into();
        }
        let why = kept(&fold(waiting(), &[second])).expect("kept");
        assert!(why.contains("more than one"), "{why}");
    }
}
