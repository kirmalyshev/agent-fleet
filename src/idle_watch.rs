//! The host's pass that tells a lead, and then the coordinator, of agents at rest beside work
//! nobody has (`idle_work`, #2576). The root coordinator's host does it for every lead; with no
//! coordinator up each host does it for the leads on it. It needs no setting and starts nobody.
//! `idle_work.json` in the data dir holds what was said, `issues.json` the open issues.
//!
//! It asks the forge, so it runs beside the loop of the passes and never holds them up.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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

#[derive(Default)]
pub struct Seen {
    at: Option<Instant>,
    runs: Arc<AtomicBool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Kept {
    #[serde(default)]
    ledger: Ledger,
    #[serde(default)]
    pace: Pace,
}

/// `gates`: what the pass before this one found.
pub(crate) fn serve(host: &Arc<Host>, seen: &mut Seen, gates: &Found) {
    if seen.at.is_some_and(|at| at.elapsed() < PASS_EVERY) || seen.runs.swap(true, Ordering::SeqCst)
    {
        return;
    }
    seen.at = Some(Instant::now());
    let (host, runs) = (host.clone(), seen.runs.clone());
    let gates = Gates {
        ended: gates.ended.clone(),
        green: gates.green.clone(),
    };
    tokio::spawn(async move {
        let _over = Over(runs);
        if let Err(err) = pass(&host, &gates, &crate::forge::program()).await {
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
async fn pass(host: &Arc<Host>, gates: &Gates, gh: &str) -> anyhow::Result<()> {
    let view = host.view()?;
    if !tells(&view.state, &host.cfg.host) {
        return Ok(());
    }
    let dir = &host.cfg.data_dir;
    let (file, issues) = (dir.join("idle_work.json"), crate::issue_list::file(dir));
    let (mut kept, _) = read::<Kept>(&file)?;
    let (mut list, _) = read::<List>(&issues)?;
    let connected = connected(dir, host.cfg.config_dir.as_deref())?;
    let now = Utc::now();
    let repos = crate::idle_work::repos(&view.state, &connected, now);
    list.refresh(gh, &repos, false).await;
    save(&issues, &list)?;
    kept.pace.note(&view.state, now);
    let room = |peaks: &BTreeMap<String, u64>, s: &State, now| {
        let rooms = crate::room::room(s, peaks, now);
        (!rooms.is_empty()).then(|| rooms.iter().map(|r| r.heavy + r.light).sum())
    };
    let config = host.cfg.config_dir.as_deref();
    let look = |s: &State, list: &List, kept: &Kept, room: Option<u64>, now| {
        let work = Work::read(s, list, gates, now);
        let leads = crate::lead_advice::leads(s, None, &crate::lead_watch::limits(config), now);
        let root = s.coordinator();
        let mine = |lead: &str| match root {
            Some(_) => true,
            None => s.agents.get(lead).is_some_and(|a| a.host == host.cfg.host),
        };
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
    // Something is due: everything it names is read once more, so that it is true when it goes.
    list.refresh(gh, &repos, true).await;
    save(&issues, &list)?;
    let peaks = peaks(host, &view.state, now).await;
    let (view, now) = (host.view()?, Utc::now());
    let room = room(&peaks, &view.state, now);
    let (say, ledger) = look(&view.state, &list, &kept, room, now);
    kept.ledger = ledger;
    // Saved first: a pass that cannot remember what it said says nothing.
    save(&file, &kept)?;
    for Ring {
        to,
        reference,
        text,
    } in say
    {
        tell(host, to, reference, text).await;
    }
    Ok(())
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
/// when the hub does not answer, and `room` then assumes a size.
async fn peaks(host: &Host, s: &State, now: DateTime<Utc>) -> BTreeMap<String, u64> {
    let since = now - Duration::hours(24);
    let events = host
        .client
        .events_of(&["agent.usage"], crate::room::cursor(s, since))
        .await
        .unwrap_or_default();
    crate::scorecard::peaks(&events, now, since)
}

/// What `doctor` says, from what this machine's host has read.
pub(crate) fn findings(s: &State, data_dir: &Path) -> Vec<crate::doctor::Finding> {
    let list = read::<List>(&crate::issue_list::file(data_dir));
    let list = list.map(|(l, _)| l).unwrap_or_default();
    crate::idle_work::findings(s, &list, Utc::now())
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

    /// A `gh` that lists issue 7 of `o/r`; once `file` is there, the issue is closed.
    fn gh(dir: &Path) -> String {
        let gh = dir.join("gh");
        crate::write_script(
            &gh,
            &format!(
                "#!/bin/sh\nstate=open; [ -e {}/closed ] && state=closed\n\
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
        std::fs::write(
            dir.join("served-repos.json"),
            json!({"o/r": dir}).to_string(),
        )
        .unwrap();
        let (host, _fake) = fake_host_with_hub(dir).await;
        let at = Utc::now() - Duration::hours(2);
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
        let tree = json!({"host": "h", "path": "/w/w", "repo": "/src/r", "branch": "w",
            "head": sha, "unpushed": 0, "dirty": 0, "dirty_submodules": 0,
            "files": ["src/x.rs"], "last_commit": at, "in_main": false, "herdr": true});
        put("host:h", "worktree.state", None, tree);
        for e in &log {
            let known: crate::event::Envelope<crate::event::Known> =
                serde_json::from_value(serde_json::to_value(e).unwrap()).unwrap();
            // The hub refuses a tell to an agent it does not know.
            host.client.write(&known).await.unwrap();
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

    #[tokio::test]
    async fn a_pass_reads_the_issues_and_tells_the_lead_once() {
        let dir = tempfile::tempdir().unwrap();
        let host = fleet(dir.path()).await;
        let gh = gh(dir.path());
        for _ in 0..2 {
            pass(&host, &Gates::default(), &gh).await.unwrap();
        }
        let told = told(&host).await;
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0].0, LEAD);
        assert!(
            told[0].1.contains("o/r#7, as task:r/7 \"the piece\""),
            "{told:?}"
        );
    }

    /// What closed between the look and the tell is not named, and nothing counts as said.
    #[tokio::test]
    async fn what_a_ring_names_is_read_again_right_before_it_goes() {
        let dir = tempfile::tempdir().unwrap();
        let host = fleet(dir.path()).await;
        let gh = gh(dir.path());
        let mut list = List::default();
        let repos = BTreeSet::from(["o/r".to_string()]);
        list.refresh(&gh, &repos, false).await;
        save(&crate::issue_list::file(dir.path()), &list).unwrap();
        std::fs::write(dir.path().join("closed"), "").unwrap();
        pass(&host, &Gates::default(), &gh).await.unwrap();
        assert_eq!(told(&host).await, []);
        std::fs::remove_file(dir.path().join("closed")).unwrap();
        list.refresh(&gh, &repos, true).await;
        save(&crate::issue_list::file(dir.path()), &list).unwrap();
        pass(&host, &Gates::default(), &gh).await.unwrap();
        assert_eq!(told(&host).await.len(), 1, "open again");
    }
}
