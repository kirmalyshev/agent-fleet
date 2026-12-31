//! The host's pass that tells a lead, and then the coordinator, of agents at rest beside work
//! nobody has (`idle_work`, #2576). The root coordinator's host does it for every lead; with no
//! coordinator up each host does it for the leads on it. It needs no setting and starts nobody.
//! `idle_work.json` in the data dir holds what was said, `issues.json` the open issues.
//!
//! It asks the forge, so it runs beside the loop of the passes and never holds them up.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::host::Host;
use crate::host::gate_green::Found;
use crate::idle_work::{Gates, Ledger, Ring, Seen as Facts, Work};
use crate::issue_list::List;
use crate::lead_watch::{read, save, tell};
use crate::quota_pace::Pace;
use crate::state::State;

const PASS_EVERY: std::time::Duration = std::time::Duration::from_secs(60);
/// After a second look that let nothing be said (no room once the agents' memory is known, a
/// piece that closed, a forge that does not answer) none follows for this long: each asks every
/// repository and reads a day of the log.
const HOLD: std::time::Duration = std::time::Duration::from_secs(5 * 60);

#[derive(Default)]
pub struct Seen {
    at: Option<Instant>,
    runs: Arc<AtomicBool>,
    held: Arc<Held>,
}

/// When a second look last let nothing be said.
#[derive(Default)]
struct Held(Mutex<Option<Instant>>);

impl Held {
    fn holds(&self) -> bool {
        let at = *self.0.lock().unwrap();
        at.is_some_and(|at| at.elapsed() < HOLD)
    }

    fn set(&self, nothing_said: bool) {
        *self.0.lock().unwrap() = nothing_said.then(Instant::now);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Kept {
    #[serde(default)]
    ledger: Ledger,
    #[serde(default)]
    pace: Pace,
    /// When the pass last read all this; the Agents page trusts it no longer than `TICK_STALE`.
    #[serde(default)]
    at: Option<DateTime<Utc>>,
    /// The room on the machines as `agent-fleet room` says it, and when it was read.
    #[serde(default)]
    room: Option<(DateTime<Utc>, u64)>,
}

/// The agents' largest memory is read from a day of the log, so not at each pass.
const ROOM_EVERY: Duration = Duration::minutes(10);

/// `gates`: what the pass before this one found.
pub(crate) fn serve(host: &Arc<Host>, seen: &mut Seen, gates: &Found) {
    if seen.at.is_some_and(|at| at.elapsed() < PASS_EVERY) || seen.runs.swap(true, Ordering::SeqCst)
    {
        return;
    }
    seen.at = Some(Instant::now());
    let (host, runs, held) = (host.clone(), seen.runs.clone(), seen.held.clone());
    let gates = Gates {
        ended: gates.ended.clone(),
        green: gates.green.clone(),
    };
    tokio::spawn(async move {
        let _over = Over(runs);
        if let Err(err) = pass(&host, &gates, &crate::forge::program(), &held).await {
            eprintln!("agent-fleet host: agents at rest: {err:#}");
        }
    });
}

/// Ends the pass also when it panics.
struct Over(Arc<AtomicBool>);

impl Drop for Over {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// One pass, with `gh` to ask the forge.
async fn pass(host: &Arc<Host>, gates: &Gates, gh: &str, held: &Held) -> anyhow::Result<()> {
    let view = host.view()?;
    if !tells(&view.state, &host.cfg.host) {
        return Ok(());
    }
    let dir = &host.cfg.data_dir;
    let (file, issues) = (dir.join("idle_work.json"), crate::issue_list::file(dir));
    let (mut kept, _) = read::<Kept>(&file)?;
    let now = Utc::now();
    let root = view.state.coordinator();
    let mine = |lead: &str| tells_lead(&view.state, root, &host.cfg.host, lead);
    let (say, ledger) = crate::idle_work::let_go(&view.state, &mine, kept.ledger, now);
    kept.ledger = ledger;
    if !say.is_empty() {
        // Before the forge is asked: these lines need no word of it.
        save(&file, &kept)?;
        tell_all(host, say).await;
    }
    let (mut list, _) = read::<List>(&issues)?;
    let connected = connected(dir, host.cfg.config_dir.as_deref())?;
    let now = Utc::now();
    let repos = crate::idle_work::repos(&view.state, &connected, now);
    list.refresh(gh, &repos, false).await;
    save(&issues, &list)?;
    // A file of its own that cannot be read stops this look alone, not the rings below.
    if let Err(e) = path(host, &view.state, &list, &kept.ledger).await {
        eprintln!("agent-fleet host: work that did not reach its end: {e:#}");
    }
    kept.pace.note(&view.state, now);
    kept.at = Some(now);
    let room = |peaks: &BTreeMap<String, u64>, s: &State, now| {
        let rooms = crate::room::room(s, peaks, now);
        (!rooms.is_empty()).then(|| rooms.iter().map(|r| r.heavy + r.light).sum())
    };
    if kept.room.is_none_or(|(at, _)| now - at >= ROOM_EVERY) {
        let peaks = peaks(host, &view.state, now).await;
        kept.room = room(&peaks, &view.state, now).map(|n| (now, n));
    }
    let config = host.cfg.config_dir.as_deref();
    let look = |s: &State, list: &List, kept: &Kept, room: Option<u64>, now| {
        let work = Work::read(s, list, gates, now);
        let leads = crate::lead_advice::leads(s, None, &crate::lead_watch::limits(config), now);
        let root = s.coordinator();
        let mine = |lead: &str| tells_lead(s, root, &host.cfg.host, lead);
        let facts = Facts {
            work: &work,
            leads: &leads,
            room,
            pace: &kept.pace,
            root,
            mine: &mine,
        };
        crate::idle_work::due(s, &facts, kept.ledger.clone(), now)
    };
    let first = room(&BTreeMap::new(), &view.state, now);
    let (say, ledger) = look(&view.state, &list, &kept, first, now);
    if say.is_empty() {
        kept.ledger = ledger;
        return Ok(save(&file, &kept)?);
    }
    if held.holds() {
        // Nothing counts as said. A look with no room says nothing and keeps who started what.
        kept.ledger = look(&view.state, &list, &kept, Some(0), now).1;
        return Ok(save(&file, &kept)?);
    }
    // Something is due: everything it names is read once more, so that it is true when it goes.
    // An issue the forge does not answer for now is not named.
    let asked = Utc::now();
    list.refresh(gh, &repos, true).await;
    save(&issues, &list)?;
    let peaks = peaks(host, &view.state, now).await;
    let (view, now) = (host.view()?, Utc::now());
    let room = room(&peaks, &view.state, now);
    let (say, ledger) = look(&view.state, &list.answered_since(asked), &kept, room, now);
    held.set(say.is_empty());
    kept.ledger = ledger;
    // Saved first: a pass that cannot remember what it said says nothing.
    save(&file, &kept)?;
    tell_all(host, say).await;
    Ok(())
}

fn path_file(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("work_path.json")
}

/// The look at work that did not reach its end (#3172), over the list this pass has just read.
/// `rings`: what this pass itself told, which the look does not say again.
async fn path(host: &Arc<Host>, s: &State, list: &List, rings: &Ledger) -> anyhow::Result<()> {
    let now = Utc::now();
    let root = s.coordinator().and_then(|r| s.agents.get(r));
    let Some(repo) = crate::work_path::own_repo().filter(|_| root.is_some()) else {
        return Ok(());
    };
    let file = path_file(&host.cfg.data_dir);
    let (before, _) = read::<crate::work_path::Ledger>(&file)?;
    let elsewhere = |what: &str| rings.named_lately(what, now);
    let (say, after) = crate::work_path::due(s, list, &repo, &elsewhere, before.clone(), now);
    if after != before {
        save(&file, &after)?;
    }
    tell_all(host, say).await;
    Ok(())
}

async fn tell_all(host: &Arc<Host>, say: Vec<Ring>) {
    for Ring {
        to,
        reference,
        text,
    } in say
    {
        tell(host, to, reference, text).await;
    }
}

/// Whether the host `name` tells `lead`: with a coordinator up the one that does the pass tells all.
fn tells_lead(s: &State, root: Option<&str>, name: &str, lead: &str) -> bool {
    root.is_some() || s.agents.get(lead).is_some_and(|a| a.host == name)
}

/// Whether the host `name` does the pass.
fn tells(s: &State, name: &str) -> bool {
    match s.coordinator().and_then(|r| s.agents.get(r)) {
        Some(root) => root.host == name,
        None => s.agents.values().any(|a| a.host == name),
    }
}

/// The connected repositories that are on GitHub.
fn connected(data_dir: &Path, config: Option<&Path>) -> anyhow::Result<BTreeSet<String>> {
    let served = crate::fleet_config::served(data_dir, config)?;
    let on_github = |r: &String| crate::forge::to_ask(r) == crate::forge::Forge::GitHub;
    Ok(served.into_keys().filter(on_github).collect())
}

/// The largest memory of each agent in the last day, as `agent-fleet room` reads it; nothing
/// when the hub does not answer, and `room` then assumes a size. With no machine that ever
/// reported there is no room to work out, so the log is not read.
async fn peaks(host: &Host, s: &State, now: DateTime<Utc>) -> BTreeMap<String, u64> {
    if s.hosts.is_empty() {
        return BTreeMap::new();
    }
    let since = now - Duration::hours(24);
    let events = host
        .client
        .events_of(&["agent.usage"], crate::room::cursor(s, since))
        .await
        .unwrap_or_default();
    crate::scorecard::peaks(&events, now, since)
}

/// What the pass on this machine keeps, for the Agents page; `None` when none ran of late.
pub(crate) fn kept_for_board(
    data_dir: &Path,
    now: DateTime<Utc>,
) -> Option<crate::idle_work::page::Read> {
    let (kept, _) = read::<Kept>(&data_dir.join("idle_work.json")).ok()?;
    let at = kept.at.filter(|at| now - *at < crate::doctor::TICK_STALE)?;
    let (list, _) = read::<List>(&crate::issue_list::file(data_dir)).ok()?;
    Some(crate::idle_work::page::Read {
        at,
        list,
        pace: kept.pace,
        room: (kept.room)
            .filter(|(at, _)| now - *at < crate::doctor::TICK_STALE)
            .map(|(_, n)| n),
    })
}

/// What `doctor` says, from what this machine's host has read.
pub(crate) fn findings(s: &State, data_dir: &Path) -> Vec<crate::doctor::Finding> {
    let list = read::<List>(&crate::issue_list::file(data_dir));
    let list = list.map(|(l, _)| l).unwrap_or_default();
    let mut out = crate::idle_work::findings(s, &list, Utc::now());
    let ledger = read::<crate::work_path::Ledger>(&path_file(data_dir));
    if let (Ok((ledger, _)), Some(repo)) = (ledger, crate::work_path::own_repo()) {
        out.extend(crate::work_path::findings(
            s,
            &list,
            &repo,
            &ledger,
            Utc::now(),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::fake_host_with_hub;
    use serde_json::json;

    const ROOT: &str = "agent:h/s/root";
    const LEAD: &str = "agent:h/s/lead";
    /// Not `a`: that one runs in the stand-in's own pane.
    const W: &str = "agent:h/s/w";

    /// A `gh` that lists issue 7 of `o/r` and notes each call in `calls`; once `closed` is there
    /// the issue is closed, once `shut` is there it answers 403.
    fn gh(dir: &Path) -> String {
        let gh = dir.join("gh");
        crate::write_script(
            &gh,
            &format!(
                "#!/bin/sh\ncd {}\necho >> calls\nstate=open; [ -e closed ] && state=closed\n\
                 [ -e shut ] && {{ printf 'HTTP/2.0 403 Forbidden\\n\\n{{}}'; exit 1; }}\n\
                 printf 'HTTP/2.0 200 OK\\n\\n[{{\"number\":7,\"state\":\"%s\",\"title\":\"the piece\",\"assignees\":[],\"created_at\":\"%s\",\"updated_at\":\"%s\"}}]' $state {now} {now}\n",
                dir.display(),
                now = Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
            ),
        );
        gh.display().to_string()
    }

    /// A coordinator, a lead with a tree in `o/r`, and its agent, which handed its work in and
    /// has rested for two hours.
    async fn fleet(dir: &Path) -> Arc<Host> {
        fleet_at_rest(dir, 2).await
    }

    async fn fleet_at_rest(dir: &Path, hours: i64) -> Arc<Host> {
        std::fs::write(
            dir.join("served-repos.json"),
            json!({"o/r": dir}).to_string(),
        )
        .unwrap();
        let (host, _fake) = fake_host_with_hub(dir).await;
        let at = Utc::now() - Duration::hours(hours);
        let mut log = Vec::new();
        let mut put = |by: &str, kind: &str, task: Option<&str>, data: serde_json::Value| {
            let actor = by.split(':').next().unwrap();
            let mut e = json!({"id": crate::event::new_id(), "v": 1, "ts": at,
                "actor": {"kind": actor, "id": by}, "project": "r", "type": kind, "data": data});
            if let Some(task) = task {
                e["task"] = json!(task);
            }
            log.push(serde_json::from_value::<crate::event::Event>(e).unwrap());
        };
        for (agent, level, lead) in [
            (ROOT, "root-coordinator", None),
            (LEAD, "domain-lead", Some(ROOT)),
            (W, "implementer", Some(LEAD)),
        ] {
            let up = json!({"agent": agent, "host": "h", "state": "idle"});
            put("host:h", "agent.up", None, up);
            let role = json!({"agent": agent, "level": level, "lead": lead});
            put("host:h", "agent.role", None, role);
        }
        let spawn = json!({"name": "w", "agent": W, "host": "h", "session": "s", "repo": "o/r",
            "branch": "w", "profile": "claude", "brief": "b", "lead": LEAD, "why": "w"});
        put(LEAD, "spawn.requested", None, spawn);
        let sha = "a".repeat(40);
        let ready = json!({"to": LEAD, "kind": "READY", "ref": "o/r#1", "text": sha});
        put(W, "msg.sent", None, ready);
        let yes = json!({"repo": "o/r", "pr": 1, "sha": sha, "verdict": "ready"});
        put(LEAD, "review.verdict", None, yes);
        let tree = json!({"host": "h", "path": "/w/w", "repo": "/src/r", "branch": "w",
            "head": sha, "unpushed": 0, "dirty": 0, "dirty_submodules": 0,
            "files": ["src/x.rs"], "last_commit": at, "in_main": false, "herdr": true});
        put("host:h", "worktree.state", None, tree);
        for e in &log {
            let known: crate::event::Envelope<crate::event::Known> =
                serde_json::from_value(serde_json::to_value(e).unwrap()).unwrap();
            // The hub refuses a tell to an agent it does not know; the rest only the pass reads.
            if known.body.type_name().starts_with("agent.") {
                host.client.write(&known).await.unwrap();
            }
            host.replica.lock().unwrap().append(e).unwrap();
        }
        host
    }

    /// The `ADVICE` tells in the hub's log: whom, and what.
    async fn told(host: &Host) -> Vec<(String, String)> {
        let events = host.client.events_of(&["msg.sent"], None).await.unwrap();
        let tells = events.into_iter().filter_map(|e| match e.body {
            crate::event::Body::Known(crate::event::Known::MsgSent(m)) => Some(m),
            _ => None,
        });
        let advice = tells.filter(|m| m.kind == "ADVICE");
        advice.map(|m| (m.to, m.text)).collect()
    }

    fn calls(dir: &Path) -> usize {
        std::fs::read_to_string(dir.join("calls")).map_or(0, |c| c.lines().count())
    }

    /// The list as a pass of a moment ago left it: issue 7 is open.
    async fn listed(dir: &Path, gh: &str) {
        let mut list = List::default();
        let repos = BTreeSet::from(["o/r".to_string()]);
        list.refresh(gh, &repos, false).await;
        save(&crate::issue_list::file(dir), &list).unwrap();
    }

    #[tokio::test]
    async fn a_pass_reads_the_issues_and_tells_the_lead_once() {
        let dir = tempfile::tempdir().unwrap();
        let host = fleet(dir.path()).await;
        let gh = gh(dir.path());
        // The other look's file cannot be read: that look is off, this ring still goes.
        std::fs::write(path_file(dir.path()), "{").unwrap();
        for _ in 0..2 {
            let held = Held::default();
            pass(&host, &Gates::default(), &gh, &held).await.unwrap();
        }
        let told = told(&host).await;
        // What it named, the look at work that did not reach its end leaves out for a day.
        let (kept, _) = read::<Kept>(&dir.path().join("idle_work.json")).unwrap();
        let named =
            |hours| (kept.ledger).named_lately("task:r/7", Utc::now() + Duration::hours(hours));
        assert!(named(0) && named(23) && !named(25), "{:?}", kept.ledger);
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0].0, LEAD);
        assert!(
            told[0]
                .1
                .contains("Nobody has: o/r#7, as task:r/7 (by date alone)."),
            "{told:?}"
        );
    }

    /// The line about an agent at rest beside its pull request (#3185) asks neither for room nor
    /// for the forge: it is what frees the memory. Said once, also after a restart.
    #[tokio::test]
    async fn an_agent_at_rest_for_long_is_said_with_no_room_and_a_silent_forge() {
        let dir = tempfile::tempdir().unwrap();
        let host = fleet_at_rest(dir.path(), 13).await;
        let full = json!({"host": "h", "disk_free": 0, "disk_total": 1, "agents": 0,
            "machine": {"cores": 8, "load1": 0.0, "load5": 0.0, "load15": 0.0,
                "memory_used": 0, "memory_total": 1u64 << 40}});
        let e = json!({"id": crate::event::new_id(), "v": 1, "ts": Utc::now(),
            "actor": {"kind": "host", "id": "host:h"}, "project": "r",
            "type": "host.health", "data": full});
        let e: crate::event::Event = serde_json::from_value(e).unwrap();
        host.replica.lock().unwrap().append(&e).unwrap();
        let room = crate::room::room(&host.view().unwrap().state, &BTreeMap::new(), Utc::now());
        assert_eq!(room.iter().map(|r| r.heavy + r.light).sum::<u64>(), 0);
        assert_eq!(room.len(), 1);
        let gh = gh(dir.path());
        std::fs::write(dir.path().join("shut"), "").unwrap();
        for _ in 0..2 {
            let held = Held::default();
            pass(&host, &Gates::default(), &gh, &held).await.unwrap();
        }
        let told = told(&host).await;
        // What it named, the look at work that did not reach its end leaves out for a day.
        let (kept, _) = read::<Kept>(&dir.path().join("idle_work.json")).unwrap();
        let named =
            |hours| (kept.ledger).named_lately("o/r#1", Utc::now() + Duration::hours(hours));
        assert!(named(0) && named(23) && !named(25), "{:?}", kept.ledger);
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0].0, LEAD);
        assert!(told[0].1.starts_with("w has rested since"), "{told:?}");
        assert!(
            told[0].1.contains("its READY for o/r#1 has its yes"),
            "{told:?}"
        );
    }

    /// The pass asks for the room again as long as none is known: that must not read a day of the
    /// log each minute while no machine has reported.
    #[tokio::test]
    async fn the_log_is_read_for_the_room_only_with_a_machine_that_reported() {
        let dir = tempfile::tempdir().unwrap();
        let host = fleet(dir.path()).await;
        let sample = json!({"id": crate::event::new_id(), "v": 1, "ts": Utc::now(),
            "actor": {"kind": "host", "id": "host:h"}, "project": "r", "type": "agent.usage",
            "data": {"agent": W, "rss_kb": 2048}});
        let sample: crate::event::Envelope<crate::event::Known> =
            serde_json::from_value(sample).unwrap();
        host.client.write(&sample).await.unwrap();
        let now = Utc::now() + Duration::seconds(5);
        let mut s = State::default();
        assert_eq!(peaks(&host, &s, now).await, BTreeMap::new());
        let h = json!({"disk_free": 1, "disk_total": 2, "agents": 1, "ts": now});
        s.hosts
            .insert("h".into(), serde_json::from_value(h).unwrap());
        let read = peaks(&host, &s, now).await;
        assert_eq!(read, BTreeMap::from([(W.to_string(), 2 << 20)]));
    }

    /// The look at work that did not reach its end (#3172) goes with this pass: told once, kept
    /// in its own file, and `doctor` reads it from there.
    #[tokio::test]
    async fn the_pass_tells_a_lead_once_of_a_task_that_ended_in_silence() {
        let dir = tempfile::tempdir().unwrap();
        let host = fleet(dir.path()).await;
        let repo = crate::work_path::own_repo().unwrap();
        let task = "task:r/own-7";
        let url = format!("https://github.com/{repo}/issues/7");
        let two_days = Utc::now() - Duration::days(2);
        for (by, kind, data) in [
            (LEAD, "task.created", json!({"title": "t", "url": url})),
            (LEAD, "task.assigned", json!({"agent": W})),
            (W, "task.state", json!({"state": "completed"})),
        ] {
            let e = json!({"id": crate::event::new_id(), "v": 1, "ts": two_days, "task": task,
                "actor": {"kind": "agent", "id": by}, "project": "r", "type": kind, "data": data});
            let e: crate::event::Event = serde_json::from_value(e).unwrap();
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        let start = json!({"start": two_days - Duration::hours(1)});
        std::fs::write(path_file(dir.path()), start.to_string()).unwrap();
        let open = json!({"7": {"title": "t", "created": two_days, "touched": two_days}});
        let list = json!({"repos": {repo: {"read": Utc::now(), "noted": two_days, "open": open}}});
        std::fs::write(crate::issue_list::file(dir.path()), list.to_string()).unwrap();
        let list: List = serde_json::from_value(list).unwrap();
        let s = host.view().unwrap().state.clone();
        for _ in 0..2 {
            path(&host, &s, &list, &Ledger::default()).await.unwrap();
        }
        let told = told(&host).await;
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0].0, LEAD);
        assert!(told[0].1.contains("task:r/own-7 ended"), "{told:?}");
        let said = findings(&s, dir.path());
        assert!(said.iter().any(|f| f.kind == "work-path"), "{said:?}");
    }

    /// What closed since the look, or what the forge does not answer for now, is not named, and
    /// nothing counts as said. No second look follows for a while: neither the forge nor the log
    /// is asked.
    #[tokio::test]
    async fn a_ring_names_only_what_was_read_right_before_it_goes() {
        for sign in ["closed", "shut"] {
            let dir = tempfile::tempdir().unwrap();
            let host = fleet(dir.path()).await;
            let gh = gh(dir.path());
            listed(dir.path(), &gh).await;
            std::fs::write(dir.path().join(sign), "").unwrap();
            let held = Held::default();
            pass(&host, &Gates::default(), &gh, &held).await.unwrap();
            assert_eq!(told(&host).await, [], "{sign}");
            assert!(held.holds(), "{sign}");

            std::fs::remove_file(dir.path().join(sign)).unwrap();
            listed(dir.path(), &gh).await;
            let before = calls(dir.path());
            pass(&host, &Gates::default(), &gh, &held).await.unwrap();
            assert_eq!(calls(dir.path()), before, "{sign}: held off");
            assert_eq!(told(&host).await, [], "{sign}");

            held.set(false);
            pass(&host, &Gates::default(), &gh, &held).await.unwrap();
            assert_eq!(told(&host).await.len(), 1, "{sign}: it was never said");
        }
    }

    /// The page has what the last pass read, for as long as `doctor` trusts a pass.
    #[test]
    fn the_page_trusts_a_pass_of_late_and_no_older_one() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        assert!(
            kept_for_board(dir.path(), now).is_none(),
            "no pass ran here"
        );
        let mut kept = Kept {
            at: Some(now - Duration::minutes(5)),
            room: Some((now - Duration::minutes(5), 4)),
            ..Default::default()
        };
        let file = dir.path().join("idle_work.json");
        save(&file, &kept).unwrap();
        assert_eq!(kept_for_board(dir.path(), now).unwrap().room, Some(4));
        kept.room = Some((now - Duration::minutes(31), 4));
        save(&file, &kept).unwrap();
        assert_eq!(kept_for_board(dir.path(), now).unwrap().room, None);
        kept.at = Some(now - Duration::minutes(31));
        save(&file, &kept).unwrap();
        assert!(kept_for_board(dir.path(), now).is_none());
    }
}
