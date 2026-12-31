//! The host's presence: each herdr pane's agent coming up, listed, back at its shell, adopted,
//! renamed and going down, the sessions it ran (`sessions.json`), and the inventory, watch and
//! presence loop that feed them.

use super::*;
use crate::mux::ServerId;
use crate::state::MUX_SUBJECT;

/// The workspace label a rename from `old` to `new` gives `label`, when the spawn made it: the
/// bare name, or the name and its issue (`spawn::label_of`: `name #12`), which keeps its suffix.
/// Any other label is someone's choice and stays (#795).
fn relabelled(label: &str, old: &str, new: &str) -> Option<String> {
    let rest = label.strip_prefix(old)?;
    let spawned = rest.is_empty()
        || rest
            .strip_prefix(" #")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    spawned.then(|| format!("{new}{rest}"))
}

/// What a rename does to the label of the workspace its agent sits in.
#[derive(Debug, PartialEq)]
pub(crate) enum LabelMove {
    Relabel {
        workspace: String,
        label: String,
    },
    /// The label stays, and why, for a person to read.
    Keep(String),
}

/// The renamed agent's own workspace takes its new name (#795): a herdr workspace with no other
/// agent in it, still labelled with the old name, is the one its spawn made for it. A pane at a
/// shell does not make it shared (#1503). `None`: there is no label to keep in step, as on Orca
/// and tmux, or it has the new name already.
pub(crate) async fn label_move(
    mux: &crate::mux::Mux,
    pane: &str,
    old: &str,
    new: &str,
) -> Result<Option<LabelMove>> {
    let (true, Some((ws, _))) = (mux.is_herdr(), pane.split_once(':')) else {
        return Ok(None);
    };
    let get = json!({ "workspace_id": ws });
    let info = match herdr_call(mux, "workspace.get", get).await {
        Ok(info) => info,
        // No such workspace: nothing to keep in step.
        Err(e) if mux_gone(&e, &["workspace_not_found"]) => return Ok(None),
        Err(e) => return Err(e),
    };
    let label = info["workspace"]["label"].as_str().unwrap_or_default();
    if relabelled(label, new, new).is_some() {
        return Ok(None);
    }
    let keeps = format!("its workspace keeps the label `{label}`");
    let Some(relabel) = relabelled(label, old, new) else {
        return Ok(Some(LabelMove::Keep(format!(
            "{keeps}: it is not the agent's old name, so someone chose it"
        ))));
    };
    let listed = herdr_call(mux, "pane.list", json!({})).await?;
    let panes = listed["panes"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("pane.list: no panes"))?;
    let other = panes.iter().find(|p| {
        p["workspace_id"] == ws
            && p["pane_id"] != pane
            && p.get("agent").is_some_and(|a| !a.is_null())
    });
    Ok(Some(match other {
        Some(p) => LabelMove::Keep(format!(
            "{keeps}: another agent is in it, in pane {}",
            p["pane_id"].as_str().unwrap_or("?")
        )),
        None => LabelMove::Relabel {
            workspace: ws.to_string(),
            label: relabel,
        },
    }))
}

fn agent_state(v: &Value) -> AgentState {
    serde_json::from_value(v.clone()).unwrap_or(AgentState::Unknown)
}

/// How long the host waits before it asks herdr again for a rename herdr refused (#711).
/// How often herdr's panes are re-read with no pushed event (#725); a push wakes presence at once.
const SLOW: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 30_000 });
const RENAME_RETRY: Duration = Duration::from_secs(300);

pub(crate) use crate::transcripts::{SESSIONS, Session, read_sessions};

/// What `save_sessions` wrote; none (or unreadable: logged) is an empty map.
pub(super) fn load_sessions(dir: &Path) -> BTreeMap<String, Session> {
    let file = dir.join(SESSIONS);
    let read = match std::fs::read_to_string(&file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return BTreeMap::new(),
        r => r.map_err(anyhow::Error::from),
    };
    read.and_then(|t| Ok(serde_json::from_str(&t)?))
        .unwrap_or_else(|e| {
            // Kept aside, not overwritten by the next save.
            let bad = dir.join(format!("{SESSIONS}.bad-{}", Utc::now().timestamp()));
            let kept = std::fs::rename(&file, &bad).map_or_else(
                |r| format!("not moved aside: {r}"),
                |()| format!("moved to {}", bad.display()),
            );
            eprintln!(
                "agent-fleet host: {} unreadable, no sessions known ({kept}): {e:#}",
                file.display()
            );
            BTreeMap::new()
        })
}

fn save_sessions(dir: &Path, s: &BTreeMap<String, Session>) -> Result<()> {
    let tmp = dir.join(format!(".{SESSIONS}.tmp"));
    let mut f = std::fs::File::create(&tmp)?;
    std::io::Write::write_all(&mut f, &serde_json::to_vec_pretty(s)?)?;
    // A power cut, the restart #404 is about, must not leave an empty file.
    f.sync_all()?;
    std::fs::rename(&tmp, dir.join(SESSIONS))?;
    Ok(())
}

/// The session herdr reports for a pane's agent (`agent_session.value`); a pane back at its
/// shell keeps its last one.
pub(super) fn session_of(info: &Value) -> Option<&str> {
    info["agent_session"]["value"]
        .as_str()
        .filter(|s| !s.is_empty())
}

/// What `HostStats.recent` says of a failed `agent.get`, `agent.rename` and `events.subscribe`.
const PANE_UNREAD: &str = "herdr did not describe this pane.";
const NOT_RENAMED: &str = "herdr did not rename the agent in this pane.";
const WATCH_LOST: &str = "The watch on this pane's status was lost. It is started again.";

impl Host {
    /// Records the agent in `pane` and publishes `agent.up`. Returns the generation to watch.
    pub(crate) async fn agent_up(&self, pane: &str, info: &Value) -> u64 {
        let report = self.next_report.fetch_add(1, Ordering::Relaxed);
        let mut write = self.panes.write().await;
        self.agent_listed_ordered(pane, info, None, Instant::now(), report, &mut write, false)
            .await
    }

    /// As `agent_up`, for a re-listing checked against `hub`, the hub's own state: the same
    /// program this host still holds and the hub has up in this pane is seen again in its
    /// session (`agent.seen`), not born again (#455). Without the hub's word it is a birth, so
    /// an agent the hub lost (a replaced log, a refused `agent.up`) comes back.
    ///
    /// `write` is the ordered permit of the herdr report this detection is part of; `report` is
    /// that report's sequence. Every publication it makes is inside the permit, so no concurrent
    /// report can move the pane between the decision and the write.
    #[allow(clippy::too_many_arguments)]
    async fn agent_listed_ordered(
        &self,
        pane: &str,
        info: &Value,
        hub: Option<&State>,
        asked: Instant,
        report: u64,
        write: &mut PaneWrite<'_>,
        keep: bool,
    ) -> u64 {
        let mut epoch = self.next_epoch.fetch_add(1, Ordering::Relaxed);
        let prior = write.get(pane);
        if prior.as_ref().is_some_and(|p| report <= p.seen()) {
            return epoch;
        }
        let named = info["name"].as_str().filter(|n| !n.is_empty());
        let kept = match named {
            Some(_) => None,
            None => {
                let mem = prior.as_ref().and_then(|p| p.name().map(str::to_string));
                mem.map(|n| (n, "pane-name-memory"))
                    .or_else(|| self.resumed(pane, info).map(|n| (n, "session")))
            }
        };
        let agent = self.agent_id(
            named
                .or(kept.as_ref().map(|(n, _)| n.as_str()))
                .unwrap_or(pane),
        );
        // herdr may still say the name a rename replaced: this pane's agent keeps the new id.
        let herdr_id = agent.clone();
        let view = hub.is_none().then(|| self.view().ok()).flatten();
        let known = hub.or(view.as_deref().map(|v| &v.state));
        let agent = known
            .and_then(|s| {
                s.renamed_to(&agent)
                    .filter(|new| s.agents.get(new).and_then(|a| a.pane.as_deref()) == Some(pane))
            })
            .cloned()
            .unwrap_or(agent);
        let agent = known
            .and_then(|s| self.held_by_fleet(s, &agent, pane, info))
            .unwrap_or(agent);
        if let Some((name, rule)) = &kept {
            if *rule == "session" {
                eprintln!(
                    "agent-fleet host: {pane} runs {name}'s last session: re-adopted as {name}"
                );
            }
            // Say who renamed and why before the `agent.up` that carries the name.
            self.publish(self.presence(Known::AgentRenamed(AgentRenamed {
                agent: agent.clone(),
                pane: pane.into(),
                from: Some(self.agent_id(pane)),
                rule: (*rule).into(),
                prev: None,
            })))
            .await;
            let params = json!({ "target": pane, "name": name });
            // Timed: this runs under the one pane write permit.
            let call = herdr_call(&self.cfg.mux, "agent.rename", params);
            let renamed = tokio::time::timeout(Duration::from_secs(10), call).await;
            match renamed.unwrap_or_else(|_| Err(anyhow::anyhow!("no answer"))) {
                Ok(_) => self.answered(name, NOT_RENAMED),
                Err(e) => {
                    self.failed(Counted::Herdr, name.as_str(), NOT_RENAMED);
                    eprintln!("agent-fleet host: rename {pane} to {name}: {e:#}");
                }
            }
        }
        self.note_session(&agent, pane, info, asked);
        let mut state = agent_state(&info["agent_status"]);
        // herdr's word does not follow a notice the screen shows (#310, #335): a pane held
        // `blocked` stays so while it does, or every listing would undo `program_screens`.
        if matches!(state, AgentState::Done | AgentState::Idle)
            && write
                .running(pane)
                .is_some_and(|l| l.state == AgentState::Blocked)
            && self.notice_stands(pane, info["agent"].as_str()).await
        {
            state = AgentState::Blocked;
        }
        // The same agent re-detected keeps its counter, so a delivery in flight still sees it.
        let held = write
            .running(pane)
            .filter(|l| l.agent == agent || l.agent == herdr_id)
            .map(|l| l.working);
        let kind = info["agent"].as_str().map(str::to_string);
        // A pane this host let go (its `agent.down` may still be in flight) is a birth.
        let owed = self.owes_up(&agent);
        if owed {
            self.publish_cleared(&agent).await;
        }
        let seen_session = hub.filter(|_| held.is_some() && !owed).and_then(|hub| {
            hub.agents
                .get(&agent)
                .filter(|a| a.pane.as_deref() == Some(pane) && !a.session.is_empty())
                .filter(|a| kind.is_none() || a.kind == kind)
                .map(|a| a.session.clone())
        });
        let body = match seen_session.clone() {
            Some(session) => Known::AgentSeen(AgentSeen {
                agent: agent.clone(),
                session,
                state,
            }),
            None => Known::AgentUp(AgentUp {
                agent: agent.clone(),
                host: self.cfg.host.clone(),
                kind,
                state,
                pane: Some(pane.to_string()),
            }),
        };
        let born = matches!(body, Known::AgentUp(_));
        let same_session = seen_session.is_some();
        let event = match body {
            Known::AgentUp(up) => self.birth(up),
            seen => self.presence(seen),
        };
        let id = event.id.clone();
        let written = self.publish(event).await;
        // A session the hub never got would have it refuse every later report of this pane.
        let session = seen_session
            .or_else(|| (!written).then(|| self.session_of(&agent)).flatten())
            .unwrap_or(id);
        // A slow re-read of an agent already up under this session is no new generation: its
        // watcher stays current instead of being orphaned, a subscription left open.
        if keep
            && same_session
            && let Some(l) = write.running(pane).filter(|l| l.agent == agent)
        {
            epoch = l.epoch;
        }
        let local = Local {
            agent: agent.clone(),
            state,
            working: held.unwrap_or(0),
            epoch,
            session,
            name: named
                .map(str::to_string)
                .or(kept.map(|(n, _)| n))
                .or_else(|| prior.and_then(|p| p.name().map(str::to_string))),
            seen: report,
        };
        if !write.apply(pane, PaneMove::Detected(local)) {
            return epoch;
        }
        if written && born {
            self.up_written(&agent);
        }
        self.wake.notify_one();
        epoch
    }

    /// Whether `pane`'s screen still shows a notice that blocks its `kind` of program.
    async fn notice_stands(&self, pane: &str, kind: Option<&str>) -> bool {
        if let Some(read) = kind.and_then(crate::program::screen::prompt_reader) {
            let shown = crate::stuck::screen_of(self, pane).await;
            return shown.and_then(|t| read(&t)) == Some(AgentState::Blocked);
        }
        let Some(read) = kind.and_then(crate::program::screen::screen_reader) else {
            return false;
        };
        let tz = *chrono::Local::now().offset();
        crate::stuck::screen_of(self, pane)
            .await
            .filter(|t| !crate::program::screen::dialog_open(t))
            .and_then(|t| read(&t, chrono::Utc::now(), tz))
            .is_some_and(|s| s.state == AgentState::Blocked)
    }

    /// Tests relist a pane without opening an inventory.
    #[cfg(test)]
    pub(super) async fn agent_listed(
        &self,
        pane: &str,
        info: &Value,
        hub: Option<&State>,
        asked: Instant,
    ) -> u64 {
        let report = self.next_report.fetch_add(1, Ordering::Relaxed);
        let mut write = self.panes.write().await;
        self.agent_listed_ordered(pane, info, hub, asked, report, &mut write, false)
            .await
    }

    /// The fleet's id for the agent in `pane` when herdr names it otherwise (`herdr agent rename`
    /// alone, #760): the agent of this host the hub has up in `pane`, while the pane runs the
    /// session this host last saw under that id and it runs in no other pane. A pane that closed
    /// and opened a new program runs another session, so it is a new agent.
    fn held_by_fleet(&self, s: &State, agent: &str, pane: &str, info: &Value) -> Option<String> {
        if s.agents.get(agent).and_then(|a| a.pane.as_deref()) == Some(pane) {
            return None;
        }
        let session = session_of(info)?;
        let prefix = self.agent_id("");
        let id = {
            let sessions = self.sessions.lock().unwrap();
            let (id, _) = s.agents.iter().find(|(id, a)| {
                id.starts_with(&prefix)
                    && a.pane.as_deref() == Some(pane)
                    && sessions.get(*id).is_some_and(|saved| saved.id == session)
            })?;
            id.clone()
        };
        (!self.panes.read().runs_elsewhere(&id, pane)).then_some(id)
    }

    /// The name of the known agent whose last session the unnamed agent in `pane` runs, unless
    /// that agent is up in another pane.
    fn resumed(&self, pane: &str, info: &Value) -> Option<String> {
        info["agent"].as_str()?;
        let id = session_of(info)?;
        let prefix = self.agent_id("");
        let agent = self
            .sessions
            .lock()
            .unwrap()
            .iter()
            .find(|(a, s)| s.id == id && a.starts_with(&prefix))
            .map(|(a, _)| a.clone())?;
        let live = self.panes.read().runs_elsewhere(&agent, pane);
        (!live).then(|| short(&agent).to_string())
    }

    /// Records the session of the agent `info` describes in `pane`, unless it is a pane-id stub.
    pub(super) fn note_session(&self, agent: &str, pane: &str, info: &Value, asked: Instant) {
        // An older answer: nothing it says is news.
        if let Some(id) = session_of(info)
            && !self.heard_session(agent, id, asked)
        {
            return;
        }
        if agent != self.agent_id(pane)
            && let (Some(kind), Some(id)) = (info["agent"].as_str(), session_of(info))
        {
            self.remember_session(agent, kind, id);
            self.session_seen(agent, pane, id);
        }
    }

    /// Whether a changed session still waits for its `agent.up` to be written.
    pub(super) fn owes_up(&self, agent: &str) -> bool {
        self.incarnations.lock().unwrap().owed_up.contains(agent)
    }

    fn up_written(&self, agent: &str) {
        self.incarnations.lock().unwrap().owed_up.remove(agent);
    }

    /// The agent in `pane` changed session in place (`/clear`): a new `agent.up`, so a report
    /// stamped with the old one is refused.
    pub(super) async fn born_again(&self, pane: &str, info: &Value) {
        let report = self.next_report.fetch_add(1, Ordering::Relaxed);
        let mut write = self.panes.write().await;
        let Some(l) = write.running(pane) else {
            return;
        };
        if l.seen >= report {
            return;
        }
        let up = AgentUp {
            agent: l.agent.clone(),
            host: self.cfg.host.clone(),
            kind: info["agent"].as_str().map(str::to_string),
            state: l.state,
            pane: Some(pane.to_string()),
        };
        self.publish_cleared(&l.agent).await;
        let event = self.birth(up);
        if !self.publish(event.clone()).await {
            return;
        }
        self.up_written(&l.agent);
        write.apply(
            pane,
            PaneMove::Adopted {
                epoch: l.epoch,
                session: event.id,
                seen: report,
            },
        );
    }

    /// An `agent.up` the fold takes: a clock stepped back since the agent's last session (#502)
    /// would mint it older, and refused, so it is numbered just after that session instead.
    fn birth(&self, up: AgentUp) -> Envelope<Known> {
        let agent = up.agent.clone();
        let mut event = self.presence(Known::AgentUp(up));
        let next = self.view().ok().and_then(|v| {
            let last = v.state.agents.last_session(&agent)?;
            older(&event.id, last)
                .then(|| ulid::Ulid::from_string(last).ok()?.increment())
                .flatten()
        });
        if let Some(next) = next {
            eprintln!(
                "agent-fleet host: the clock is behind the last session of {agent}: its agent.up is numbered after it"
            );
            event.id = next.to_string();
        }
        event
    }

    async fn publish_cleared(&self, agent: &str) {
        let cleared = AgentCleared {
            agent: agent.into(),
        };
        self.publish(self.presence(Known::AgentCleared(cleared)))
            .await;
    }

    /// Records `agent`'s session on disk when it changed. A session is one agent's: an agent
    /// that ran it before (an `adopt` under another name) no longer does.
    // ponytail: one entry per named agent ever run here, never pruned; prune by age if it grows.
    pub(super) fn remember_session(&self, agent: &str, kind: &str, id: &str) {
        let new = Session {
            id: id.into(),
            kind: kind.into(),
        };
        let mut s = self.sessions.lock().unwrap();
        if s.get(agent) == Some(&new) {
            return;
        }
        let before = s.clone();
        s.retain(|_, v| v.id != id);
        s.insert(agent.into(), new);
        if let Err(e) = save_sessions(&self.cfg.data_dir, &s) {
            eprintln!(
                "agent-fleet host: save the session of {agent} (the next agent.up retries): {e:#}"
            );
            *s = before;
        }
    }

    /// `pane` is at its shell (`info` has no `agent`). If it held a known agent the hub had up
    /// (`was_up`), by its last session or by name, tell that agent's lead how to resume it;
    /// nothing is started. The root coordinator's report goes to every domain lead that is up.
    /// An agent that left its pane on purpose was taken down then, so it is not reported.
    #[cfg(test)]
    pub(crate) async fn at_shell(&self, pane: &str, info: &Value, was_up: &HashSet<String>) {
        let report = self.next_report.fetch_add(1, Ordering::Relaxed);
        let mut write = self.panes.write().await;
        self.at_shell_ordered(pane, info, was_up, report, &mut write)
            .await;
    }

    /// `at_shell` inside the ordered permit of its report.
    async fn at_shell_ordered(
        &self,
        pane: &str,
        info: &Value,
        was_up: &HashSet<String>,
        report: u64,
        write: &mut PaneWrite<'_>,
    ) {
        if !info["agent"].is_null() {
            return;
        }
        let prefix = self.agent_id("");
        let found = {
            let s = self.sessions.lock().unwrap();
            let by_session = session_of(info)
                .and_then(|id| s.iter().find(|(a, v)| v.id == id && a.starts_with(&prefix)));
            let by_name = || {
                let name = info["name"].as_str().filter(|n| !n.is_empty())?;
                s.get_key_value(&self.agent_id(name))
            };
            by_session
                .or_else(by_name)
                .map(|(a, v)| (a.clone(), v.clone()))
        };
        let Some((agent, sess)) = found else { return };
        let owed = matches!(
            write.get(pane),
            Some(Pane::AtShell { agent: ref a, reported: false, .. }) if *a == agent
        );
        if write.runs_elsewhere(&agent, pane) || !(owed || was_up.contains(&agent)) {
            return;
        }
        if !write.apply(
            pane,
            PaneMove::ShellOwed {
                agent: agent.clone(),
                seen: report,
            },
        ) {
            return;
        }
        // After a herdr restart the shell is in a new pane: the program ended all the same.
        self.ended(&agent);
        self.publish_cleared(&agent).await;
        let resume = crate::program::start::resume_command(&sess.kind, &sess.id);
        let name = short(&agent);
        let text = format!(
            "{name} is back at its shell in {pane} after a herdr restart; nothing was started. Resume it with: herdr pane run {pane} '{resume}'"
        );
        eprintln!("agent-fleet host: {name} is back at its shell in {pane} after a herdr restart");
        let leads = self.at_shell_leads(&agent);
        if leads.is_empty() {
            eprintln!(
                "agent-fleet host: nobody is up to hear that {name} is at its shell; the next inventory tries again"
            );
            return;
        }
        let mut all = true;
        for to in leads {
            let m = Known::MsgSent(MsgSent {
                to,
                kind: "BLOCKED".into(),
                reference: name.into(),
                text: text.clone(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            if !self.publish(self.presence(m)).await {
                eprintln!(
                    "agent-fleet host: the at-shell report of {name} was not written; the next inventory tries again"
                );
                all = false;
            }
        }
        if all {
            write.apply(pane, PaneMove::ShellReported { agent });
        }
    }

    /// Who hears that `agent` is at its shell: every up domain lead for the root coordinator,
    /// else its lead (its role's, else its spawn's, else the coordinator). None without a view:
    /// the coordinator may be the very agent at its shell.
    pub(super) fn at_shell_leads(&self, agent: &str) -> Vec<String> {
        let v = match self.view() {
            Ok(v) => v,
            Err(e) => {
                eprintln!("agent-fleet host: who hears that {agent} is at its shell: {e:#}");
                return Vec::new();
            }
        };
        let s = &v.state;
        if s.roles
            .get(agent)
            .is_some_and(|r| r.level == Level::RootCoordinator)
        {
            return s
                .roles
                .iter()
                .filter(|(id, r)| r.level == Level::DomainLead && s.agents.contains_key(id))
                .map(|(id, _)| id.clone())
                .collect();
        }
        let lead = s
            .roles
            .get(agent)
            .and_then(|r| r.lead.clone())
            .or_else(|| crate::state::find_spawn(s, agent).map(crate::state::lead_of));
        vec![lead.unwrap_or_else(|| COORDINATOR.into())]
    }

    /// `agent-fleet adopt` renamed `pane` in herdr: register its agent under the new name.
    pub(crate) async fn adopt(self: &Arc<Self>, pane: &str) {
        match herdr_call(&self.cfg.mux, "agent.get", json!({ "target": pane })).await {
            Ok(info) => {
                self.answered(&self.subject_of(pane), PANE_UNREAD);
                self.adopted(pane, &info["agent"]).await
            }
            Err(e) => {
                self.failed(Counted::Herdr, self.subject_of(pane), PANE_UNREAD);
                eprintln!("agent-fleet host: adopt {pane}: {e:#}");
            }
        }
    }

    /// Up under the name `info` carries; the record it had in this pane (the pane-id stub, or
    /// any other) goes down, `adopted as <name>`, unless another pane still holds that agent.
    pub(crate) async fn adopted(self: &Arc<Self>, pane: &str, info: &Value) {
        // The agent quit since `adopt` ran (or the event is replayed after a restart): a bare
        // shell is not an agent, and nothing would ever take the phantom down.
        if info["agent"].is_null() {
            return;
        }
        let report = self.next_report.fetch_add(1, Ordering::Relaxed);
        let mut write = self.panes.write().await;
        let ran = write.running(pane);
        let old = ran
            .as_ref()
            .map_or_else(|| self.agent_id(pane), |l| l.agent.clone());
        let epoch = self
            .agent_listed_ordered(pane, info, None, Instant::now(), report, &mut write, false)
            .await;
        let new = write.running(pane).map(|l| l.agent.clone());
        let held = write.agents().iter().any(|(_, l)| l.agent == old);
        if let Some(new) = &new
            && *new != old
            && let Some(ran) = &ran
        {
            self.hand_over_ordered(ran, report, &mut write);
        }
        // With no record of its own, only a session the hub has up in this very pane.
        let session = ran.map(|l| l.session).or_else(|| {
            let view = self.view().ok()?;
            let a = view.state.agents.get(&old)?;
            (a.pane.as_deref() == Some(pane)).then(|| a.session.clone())
        });
        // No session known: the hub has nothing up under `old` in this pane, so there is no
        // down to write (#574: a down names the session it ends).
        if let Some(new) = new.filter(|n| *n != old && !held)
            && session.is_some()
        {
            self.publish(self.presence(Known::AgentDown(AgentDown {
                agent: old,
                reason: Some(format!("adopted as {}", crate::agent_id::short(&new))),
                session,
            })))
            .await;
        }
        drop(write);
        self.watch_pane(pane.to_string(), epoch);
    }

    /// Moves the label of the renamed agent's workspace, as `label_move` says.
    async fn relabel_workspace(&self, pane: &str, old: &str, new: &str) -> Result<()> {
        match label_move(&self.cfg.mux, pane, old, new).await? {
            Some(LabelMove::Relabel { workspace, label }) => {
                let params = json!({ "workspace_id": workspace, "label": label });
                herdr_call(&self.cfg.mux, "workspace.rename", params).await?;
            }
            Some(LabelMove::Keep(why)) => eprintln!("agent-fleet host: {pane}: {why}"),
            None => {}
        }
        Ok(())
    }

    /// `agent-fleet rename` renamed an agent of this host (#711): its pane record takes the new
    /// id, in place, so its session and counters go on, and its herdr pane the new name. A herdr
    /// rename that failed is tried again `RENAME_RETRY` later (`failed`: pane -> when).
    pub(crate) async fn renamed(&self, state: &State, failed: &mut HashMap<String, Instant>) {
        let prefix = self.agent_id("");
        // The earlier session leaves the name before its successor takes it (#1356).
        let left = state
            .successors
            .iter()
            .filter(|(prev, name)| crate::state::is_prev_of(prev, name))
            .map(|(prev, name)| (name, prev));
        for (old, new) in left.chain(&state.renamed) {
            let Some(pane) = state
                .agents
                .get(new)
                .filter(|_| new.starts_with(&prefix))
                .and_then(|a| a.pane.clone())
            else {
                continue;
            };
            let report = self.next_report.fetch_add(1, Ordering::Relaxed);
            let mut write = self.panes.write().await;
            let name = crate::agent_id::short(new);
            // Done once the record has the new id and herdr the new name.
            let Some(mut l) = write.running(&pane).filter(|l| {
                l.agent == *old || (l.agent == *new && l.name.as_deref() != Some(name))
            }) else {
                continue;
            };
            if l.agent == *new
                && failed
                    .get(&pane)
                    .is_some_and(|t| t.elapsed() < RENAME_RETRY)
            {
                continue;
            }
            failed.remove(&pane);
            {
                let params = json!({ "target": pane, "name": name });
                let old_name = crate::agent_id::short(old);
                // The pane and then its own workspace (#795).
                let call = async {
                    herdr_call(&self.cfg.mux, "agent.rename", params).await?;
                    // ponytail: the label is cosmetic, so a failed relabel is logged, not
                    // retried; retry it on its own if labels are seen to stay stale.
                    // The workspace of one taken in is a person's: a succession leaves its
                    // label (#3075).
                    let theirs = crate::state::is_prev_of(new, old) && state.adopted(new);
                    if !theirs && let Err(e) = self.relabel_workspace(&pane, old_name, name).await {
                        eprintln!("agent-fleet host: relabel the workspace of {pane}: {e:#}");
                    }
                    anyhow::Ok(())
                };
                // Timed: this runs under the one pane write permit.
                match tokio::time::timeout(Duration::from_secs(10), call)
                    .await
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("no answer")))
                {
                    Ok(_) => {
                        self.rename_failures(old_name, name);
                        self.answered(name, NOT_RENAMED);
                        l.name = Some(name.to_string());
                    }
                    Err(e) => {
                        self.rename_failures(old_name, name);
                        self.failed(Counted::Herdr, name, NOT_RENAMED);
                        eprintln!("agent-fleet host: rename {pane} to {name} (retried): {e:#}");
                        failed.insert(pane.clone(), Instant::now());
                    }
                }
            }
            let moved = l.agent == *old;
            l.agent = new.clone();
            l.seen = report;
            write.apply(&pane, PaneMove::Detected(l));
            drop(write);
            if moved {
                let mut inc = self.incarnations.lock().unwrap();
                // A successor's counts go on past those of the sessions that had its name, so a
                // ring to one of them is never taken for a ring to it (`Key::same`).
                let past = state
                    .successors
                    .iter()
                    .filter(|(prev, name)| *name == new && crate::state::is_prev_of(prev, name))
                    .map(|(prev, _)| inc.life.get(prev).copied().unwrap_or(0) + 1)
                    .max()
                    .unwrap_or(0);
                let life = inc.life.remove(old).unwrap_or(0) + past;
                if life > 0 {
                    inc.life.insert(new.clone(), life);
                }
                let sessions: Vec<_> = inc
                    .session
                    .keys()
                    .filter(|(a, _)| a == old)
                    .cloned()
                    .collect();
                for k in sessions {
                    if let Some(v) = inc.session.remove(&k) {
                        inc.session.insert((new.clone(), k.1 + past), v);
                    }
                }
                if let Some(t) = inc.asked.remove(old) {
                    inc.asked.insert(new.clone(), t);
                }
                if inc.owed_up.remove(old) {
                    inc.owed_up.insert(new.clone());
                }
            }
            let mut sessions = self.sessions.lock().unwrap();
            if let Some(v) = sessions.remove(old) {
                sessions.insert(new.clone(), v);
                if let Err(e) = save_sessions(&self.cfg.data_dir, &sessions) {
                    eprintln!("agent-fleet host: save the session of {new}: {e:#}");
                }
            }
        }
    }

    /// Records `before` as the server that lists `pane`, if it still answers after its listing
    /// did: then the listing was its own.
    async fn note_server(&self, pane: &str, before: Option<ServerId>) {
        if let Some(before) = before
            && self.cfg.mux.server().await.is_ok_and(|now| now == before)
        {
            self.pane_servers
                .lock()
                .unwrap()
                .insert(pane.into(), before);
        }
    }

    /// The multiplexer told of a close of `pane`. It takes what the agent left (`closed`, the
    /// reason) only when the server that listed it is still the one answering and says itself
    /// the pane is gone. A server that ended, or came back with its pane ids handed out again,
    /// proves nothing: the agent goes down as a listing gap does, and keeps everything (#2215).
    async fn pane_close(self: &Arc<Self>, pane: &str, closed: &str) {
        let seen = self.pane_servers.lock().unwrap().get(pane).cloned();
        // The list first, then who serves: a server never comes back once it ended.
        let proved = match seen {
            Some(seen) => {
                matches!(self.cfg.mux.lists(pane).await, Ok(false))
                    && self.cfg.mux.server().await.is_ok_and(|now| now == seen)
            }
            None => false,
        };
        if !proved && self.panes.read().running(pane).is_some() {
            eprintln!(
                "agent-fleet host: the server {pane} ran on does not confirm its close: nothing of its agent is removed"
            );
        }
        // Handled: the next agent listed in this pane id is noted anew.
        self.pane_servers.lock().unwrap().remove(pane);
        let reason = if proved { closed } else { "gone from herdr" };
        self.agent_down(pane, reason).await;
    }

    /// Forgets `pane`. `agent.down` is published only if that agent is not alive in another pane
    /// (a moved pane, or herdr restored with the agent elsewhere).
    pub(crate) async fn agent_down(self: &Arc<Self>, pane: &str, reason: &str) {
        self.agent_down_of(pane, None, reason).await;
    }

    /// As `agent_down`; with `epoch`, only while the pane still holds that generation.
    async fn agent_down_of(self: &Arc<Self>, pane: &str, epoch: Option<u64>, reason: &str) {
        // A shell is what a crash leaves in a pane too. Where another server answers than the
        // one the agent ran under, it is lost, and keeps what a return needs (#2215).
        let agent = self.panes.read().running(pane).map(|l| l.agent.clone());
        let unsure = match &agent {
            Some(a) if reason == "agent left the pane" => self.ran_elsewhere(pane, a).await,
            _ => false,
        };
        let report = self.next_report.fetch_add(1, Ordering::Relaxed);
        let mut write = self.panes.write().await;
        if epoch.is_some_and(|e| !write.running(pane).is_some_and(|l| l.epoch == e)) {
            return;
        }
        let reason = self.reason_of(Some(pane), reason);
        let ran = write.running(pane);
        let left = reason == "agent left the pane";
        // A restart emptied it and fills it again.
        if left && self.restart_holds(pane) {
            return;
        }
        let moved = if left {
            let generation = epoch.or(ran.as_ref().map(|l| l.epoch));
            generation.is_some_and(|epoch| {
                write.apply(
                    pane,
                    PaneMove::Left {
                        epoch,
                        seen: report,
                    },
                )
            })
        } else {
            write.apply(pane, PaneMove::Closed { seen: report })
        };
        if !moved {
            return;
        }
        self.forget_ran(pane);
        let Some(l) = ran else { return };
        if write.agents().iter().any(|(_, o)| o.agent == l.agent) {
            self.hand_over_ordered(&l, report, &mut write);
            return;
        }
        let booked = if unsure { "gone from herdr" } else { reason };
        self.comeback_down(&l.agent);
        // Every attempt made on it is an older one now.
        self.ended(&l.agent);
        if booked != "gone from herdr" {
            self.comeback_ended(&l.agent);
        } else if unsure {
            self.comeback_at_shell(&l.agent);
        }
        // Read before `agent.down` is applied: it drops the agent, and its spawn record with it
        // once that is 24 h old. Only a real close retires; a pane its agent merely left, or a
        // herdr listing gap, leaves a live shell in the tree.
        let closed = matches!(reason, "pane closed" | "workspace closed");
        let target = closed.then(|| self.retire_target(&l.agent)).flatten();
        let written = self
            .publish(self.presence(Known::AgentDown(AgentDown {
                session: Some(l.session.clone()),
                agent: l.agent.clone(),
                reason: Some(booked.into()),
            })))
            .await;
        // A written down the fold did not take: a newer incarnation holds the name.
        if written
            && self
                .view()
                .is_ok_and(|v| v.state.agents.contains_key(&l.agent))
        {
            eprintln!(
                "agent-fleet host: {} is up in a newer session: nothing cleaned",
                l.agent
            );
            return;
        }
        // A closed pane's agent is gone, so is any use of its scratch dir: remove it now,
        // not in the retire that may follow. That one can end minutes later, when a respawn
        // under the same name already uses the dir; and none follows for a handoff's old
        // agent, a tree already removed or, on a close alone, a repo without a `retire` hook.
        let view = self.view().ok();
        let respawning = view
            .as_ref()
            .is_some_and(|v| crate::cache::respawning(&v.state, &l.agent));
        if closed
            && !respawning
            && let Some(d) = crate::tmpdir::dir(&l.agent)
        {
            // A retire closed this pane and has not removed its tree (#1444).
            if crate::tmpdir::held(&d) {
                eprintln!(
                    "agent-fleet host: scratch dir {} kept: a retire holds it",
                    d.display()
                );
            } else {
                // What it left running in there is found first (#1440); the stop takes its
                // grace beside this report, not inside it.
                if let Some(v) = view {
                    self.stop_scratch_leaks(v, &l.agent).await;
                }
                crate::tmpdir::remove_logged(&d);
                // A test's host never reads the machine's own folders.
                if !cfg!(test)
                    && let Some(home) = crate::tmpdir::home()
                {
                    crate::scan::remove_sandbox_leftovers(&crate::scan::grok_home(&home));
                }
            }
        }
        if let Some((repo, wt, issue)) = target {
            self.retire_closed(l.agent, repo, wt, issue);
        }
    }

    /// `closed` no longer runs its agent but other panes of that name do. If the hub holds the
    /// agent in `closed`'s session, they speak for it from now: else nobody could end it.
    fn hand_over_ordered(&self, closed: &Local, report: u64, write: &mut PaneWrite<'_>) {
        if self.session_of(&closed.agent).as_ref() != Some(&closed.session) {
            return;
        }
        let others: Vec<(String, u64)> = write
            .agents()
            .into_iter()
            .filter(|(_, l)| l.agent == closed.agent)
            .map(|(p, l)| (p, l.epoch))
            .collect();
        for (pane, epoch) in others {
            let adopted = PaneMove::Adopted {
                epoch,
                session: closed.session.clone(),
                seen: report,
            };
            if !write.apply(&pane, adopted) {
                eprintln!(
                    "agent-fleet host: {pane} did not take {}'s session",
                    closed.agent
                );
            }
        }
    }

    /// herdr's current list, reconciled against what the hub believes about this session: agents
    /// it has but herdr does not are marked down. Returns the panes to watch.
    pub(super) async fn inventory(self: &Arc<Self>) -> Result<Vec<(String, u64)>> {
        let read = self.inventory_keeping(false).await?;
        let first = crate::host_start::First::Panes;
        self.start.first(&self.cfg.data_dir, first);
        Ok(read)
    }

    /// Why the agent of `pane` goes down: `reason`, unless it is a taken chat given back.
    fn reason_of<'a>(&self, pane: Option<&str>, reason: &'a str) -> &'a str {
        if pane.is_some_and(|p| self.cfg.mux.released(p)) {
            "released"
        } else {
            reason
        }
    }

    /// What `stats` says of each taken chat the hub does not take in, while the file names it.
    pub(super) fn refused_adoption_errors(&self) -> Vec<crate::event::HostError> {
        let named = self.cfg.mux.taken_chats();
        let mut refused = self.refused_adoptions.lock().unwrap();
        // Given back, or taken out by `--take` after the refusal: nothing is left to say.
        refused.retain(|_, r| named.iter().any(|c| c.name == r.chat.name));
        refused
            .iter()
            .map(|(agent, r)| crate::event::HostError {
                at: r.at,
                kind: "write".into(),
                subject: crate::host::short(agent).into(),
                text: "The hub does not take this taken chat in; the host's log says why.".into(),
                recovered_at: None,
            })
            .collect()
    }

    /// A chat taken in (#2193) is up once it is listed; only then does the hub take its
    /// adoption. Written in the same pass, and again at each pass until it is in the log.
    async fn adopt_taken(&self, pane: &str) {
        let Some(chat) = self.cfg.mux.taken_chat(pane) else {
            return;
        };
        let (Some(repo), Some(profile)) = (chat.repo.clone(), chat.profile.clone()) else {
            return;
        };
        let agent = self.agent_id(&chat.name);
        let Ok(view) = self.view() else {
            return;
        };
        if !view.state.agents.contains_key(&agent) || view.state.adopted(&agent) {
            self.refused_adoptions.lock().unwrap().remove(&agent);
            return;
        }
        let event = self.presence(Known::AgentAdopted(crate::event::AgentAdopted {
            agent: agent.clone(),
            repo,
            profile,
            worktree: None,
            branch: None,
            lead: chat.lead.clone(),
        }));
        // Asked here first: what the hub would refuse by this host's own view is never sent.
        // What only the hub knew is sent again once the entry changes.
        match view.state.refuses_adoption(&event.clone().into_event()) {
            Some(why) => return self.adoption_refused(agent, chat, why, false),
            None => {
                let refused = self.refused_adoptions.lock().unwrap();
                if refused
                    .get(&agent)
                    .is_some_and(|r| r.by_hub && r.chat == chat)
                {
                    return;
                }
            }
        }
        match self.publish_outcome(event).await {
            PublishOutcome::Refused(why) => self.adoption_refused(agent, chat, why, true),
            PublishOutcome::Written { .. } => {
                self.refused_adoptions.lock().unwrap().remove(&agent);
            }
            // The hub is away: nothing is kept, and the next pass tries again.
            PublishOutcome::Unwritten(_) => {}
        }
    }

    fn adoption_refused(
        &self,
        agent: String,
        chat: crate::mux::taken::Chat,
        why: String,
        by_hub: bool,
    ) {
        let mut refused = self.refused_adoptions.lock().unwrap();
        if refused
            .get(&agent)
            .is_some_and(|r| r.chat == chat && r.why == why)
        {
            return;
        }
        let name = &chat.name;
        eprintln!(
            "agent-fleet host: {agent} is not taken in: {why}. To try again: agent-fleet found \
             --release {name}, then --take it anew"
        );
        let at = Utc::now();
        let entry = RefusedAdoption {
            chat,
            why,
            by_hub,
            at,
        };
        refused.insert(agent, entry);
    }

    /// `inventory`; `keep` leaves the epoch of an agent still up under its session, so the
    /// watcher it already has stays current (the slow re-read, #725).
    async fn inventory_keeping(self: &Arc<Self>, keep: bool) -> Result<Vec<(String, u64)>> {
        // One sequence for every row of this list. A detection applied after it has a newer one,
        // so this older answer cannot take it down (#535).
        let report = self.next_report.fetch_add(1, Ordering::Relaxed);
        let asked = Instant::now();
        // The hub's view, not the replica's: at start the replica may not have synced yet. Read
        // before the list so no session it names can be newer than the panes it is paired with.
        let hub = self.client.state().await.ok();
        let server = self.cfg.mux.server().await.ok();
        let list = herdr_call(&self.cfg.mux, "agent.list", json!({})).await?;
        let server = match server {
            Some(s) if self.cfg.mux.server().await.is_ok_and(|now| now == s) => Some(s),
            _ => None,
        };
        // Absence is decided from a well-formed list only: no `agents` array decides nothing.
        let Some(agents) = list["agents"].as_array() else {
            bail!("agent.list answered without agents");
        };
        let entries: Vec<&Value> = agents.iter().collect();
        // A pane at its shell holds no agent (#402): it is not up, only maybe reported below.
        let running: HashSet<&str> = entries
            .iter()
            .filter(|a| !a["agent"].is_null())
            .filter_map(|a| a["pane_id"].as_str())
            .collect();
        let known = match &hub {
            Some(s) => s.clone(),
            None => self.view()?.state.clone(),
        };
        // Panes herdr lists with no program in them: what ran there ended.
        let shells: HashSet<&str> = entries
            .iter()
            .filter(|a| a["agent"].is_null())
            .filter_map(|a| a["pane_id"].as_str())
            .filter(|p| !self.restart_holds(p))
            .collect();

        if let Some(s) = &server {
            self.comeback_look(s);
        }

        // The whole reconciliation is one ordered report: absence, detections, downs and shell
        // reports are decided against one pane state, with no watcher or adoption in between.
        let mut write = self.panes.write().await;
        let mut gone: Vec<(String, Local)> = Vec::new();
        for pane in write.ids() {
            if running.contains(pane.as_str()) || self.restart_holds(&pane) {
                continue;
            }
            let ran = write.running(&pane);
            let listed = entries.iter().any(|a| a["pane_id"] == pane.as_str());
            if write.apply(
                &pane,
                PaneMove::Unlisted {
                    listed,
                    seen: report,
                },
            ) && let Some(l) = ran
            {
                gone.push((pane, l));
            }
        }

        let mut watch = Vec::new();
        for a in entries.iter().filter(|a| !a["agent"].is_null()) {
            let pane = a["pane_id"].as_str().unwrap_or_default().to_string();
            if let Some(s) = &server {
                self.pane_servers
                    .lock()
                    .unwrap()
                    .insert(pane.clone(), s.clone());
            }
            let epoch = self
                .agent_listed_ordered(&pane, a, hub.as_ref(), asked, report, &mut write, keep)
                .await;
            self.adopt_taken(&pane).await;
            watch.push((pane, epoch));
        }
        self.inventoried.store(true, Ordering::Release);
        let live: HashSet<String> = write.agents().into_iter().map(|(_, l)| l.agent).collect();
        let prefix = self.agent_id("");
        let at_shell = gone
            .iter()
            .map(|(p, l)| (p.as_str(), &l.agent))
            .chain(
                known
                    .agents
                    .iter()
                    .filter_map(|(id, a)| Some((a.pane.as_deref()?, id))),
            )
            .filter(|(p, a)| shells.contains(p) && a.starts_with(&prefix) && !live.contains(*a))
            .map(|(_, a)| a.clone())
            .collect::<BTreeSet<String>>();
        for agent in &at_shell {
            self.ended(agent);
        }
        // The down of a pane that was removed carries the session that pane held. A hub-known
        // agent with no such pane carries only the hub's own session when that session is not a
        // newer replacement already up elsewhere (#531 round 3).
        let mut down: BTreeMap<String, Option<String>> = BTreeMap::new();
        for (_, l) in &gone {
            if live.contains(&l.agent) {
                self.hand_over_ordered(l, report, &mut write);
            } else if l.agent.starts_with(&prefix) {
                let held = self.session_of(&l.agent).as_ref() == Some(&l.session);
                let session = down.entry(l.agent.clone()).or_default();
                if held || session.is_none() {
                    *session = Some(l.session.clone());
                }
            }
        }
        for (id, a) in &known.agents {
            // A rename since the hub was read: the pane holds this very session under the new id.
            let renamed = a
                .pane
                .as_deref()
                .and_then(|p| write.running(p))
                .is_some_and(|l| !a.session.is_empty() && l.session == a.session && l.agent != *id);
            let held = a.pane.as_deref().is_some_and(|p| self.restart_holds(p));
            if id.starts_with(&prefix) && !live.contains(id) && !renamed && !held {
                down.entry(id.clone())
                    .or_insert_with(|| (!a.session.is_empty()).then(|| a.session.clone()));
            }
        }
        for (agent, session) in down {
            // A shell where the program was proves it ended; a listing gap proves nothing.
            if at_shell.contains(&agent) {
                self.publish_cleared(&agent).await;
            }
            // A legacy record with no session: a down must name one (#574).
            let Some(session) = session else { continue };
            let pane = known.agents.get(&agent).and_then(|a| a.pane.as_deref());
            let reason = self.reason_of(pane, "gone from herdr").to_string();
            self.publish(self.presence(Known::AgentDown(AgentDown {
                session: Some(session),
                agent,
                reason: Some(reason),
            })))
            .await;
        }
        // After every pane is up: a domain lead listed after the pane hears it too.
        let was_up: HashSet<String> = known.agents.keys().cloned().collect();
        for a in entries.iter().filter(|a| a["agent"].is_null()) {
            let pane = a["pane_id"].as_str().unwrap_or_default();
            if self.restart_holds(pane) {
                continue;
            }
            self.at_shell_ordered(pane, a, &was_up, report, &mut write)
                .await;
        }
        if let Some(server) = server {
            let up = write.agents().into_iter();
            self.comeback_listed(server, up.map(|(p, l)| (l.agent, p)).collect());
        }
        Ok(watch)
    }

    /// One status watcher per agent generation (herdr scopes `pane.agent_status_changed` to a
    /// pane). It re-subscribes with backoff whenever herdr drops it, and stops once the pane
    /// closes or holds a newer agent.
    pub(super) fn watch_pane(self: &Arc<Self>, pane: String, epoch: u64) {
        let host = self.clone();
        tokio::spawn(async move {
            let mut wait = Duration::from_secs(1);
            while host.current(&pane, epoch) {
                match host.watch(&pane, epoch).await {
                    Ok(()) => return,
                    Err(why) => {
                        host.failed(Counted::Herdr, host.subject_of(&pane), WATCH_LOST);
                        eprintln!("agent-fleet host: watch {pane}: {why:#}; again in {wait:?}");
                        tokio::time::sleep(wait).await;
                        wait = backoff(wait);
                    }
                }
            }
        });
    }

    /// `Ok` when the watch is over for good (agent gone, or superseded); `Err` when it was lost.
    pub(super) async fn watch(self: &Arc<Self>, pane: &str, epoch: u64) -> Result<()> {
        let sub = json!([{ "type": "pane.agent_status_changed", "pane_id": pane }]);
        let mut sub = herdr_subscribe(&self.cfg.mux, sub).await?;
        // Catch up on whatever changed before the subscription existed.
        let server = self.cfg.mux.server().await.ok();
        let info = match herdr_call(&self.cfg.mux, "agent.get", json!({ "target": pane })).await {
            // The seat's chat left the port: no event says so as a closed pane's does, and the
            // coordinator may live on in another pane under the same id (#2227).
            Err(e)
                if pane == crate::mux::SEAT_PANE
                    && crate::mux::mux_gone(&e, &["pane_not_found"]) =>
            {
                return Ok(());
            }
            got => got?,
        };
        self.answered(&self.subject_of(pane), WATCH_LOST);
        // Only a blank is filled: a later server's agent in a reused pane id is the inventory's
        // or a detection's to record, with the pane's record.
        if running_agent(&info).is_some() && !self.pane_servers.lock().unwrap().contains_key(pane) {
            self.note_server(pane, server).await;
        }
        if running_agent(&info).is_none() && !self.restart_holds(pane) {
            self.agent_down_of(pane, Some(epoch), "agent left the pane")
                .await;
            return Ok(());
        }
        self.observe(pane, epoch, agent_state(&info["agent"]["agent_status"]))
            .await;
        while let Some(line) = sub.next_line().await? {
            if !self.current(pane, epoch) {
                return Ok(());
            }
            let Ok(ev) = serde_json::from_str::<Value>(&line) else {
                let line = crate::cmdline::unlogged(&line);
                eprintln!("agent-fleet host: unreadable herdr event: {line}");
                continue;
            };
            if ev["event"] != "pane.agent_status_changed" {
                continue;
            }
            if ev["data"]["agent"].is_null() {
                if self.restart_holds(pane) {
                    continue;
                }
                self.agent_down_of(pane, Some(epoch), "agent left the pane")
                    .await;
                return Ok(());
            }
            self.observe(pane, epoch, agent_state(&ev["data"]["agent_status"]))
                .await;
        }
        bail!("herdr ended the subscription")
    }

    /// Publishes a state change, then records it: a waiter that sees the record can rely on the
    /// event being in the log.
    async fn observe(&self, pane: &str, epoch: u64, state: AgentState) {
        // herdr's `done` or `idle` does not end a prompt the screen still shows (#2891): a
        // stretch broken here would start the time at it over.
        if matches!(state, AgentState::Done | AgentState::Idle) && self.prompt_stands(pane).await {
            return;
        }
        self.observe_from(pane, epoch, None, state).await;
    }

    /// Whether `pane` is held `blocked` and its program's own prompt is still on its screen.
    async fn prompt_stands(&self, pane: &str) -> bool {
        let held = self.panes.read().agents().find_map(|(p, l)| {
            (p == pane && l.state == AgentState::Blocked).then(|| l.agent.clone())
        });
        let Some(agent) = held else { return false };
        let kind = self
            .view()
            .ok()
            .and_then(|v| v.state.agents.get(&agent)?.kind.clone());
        kind.as_deref()
            .is_some_and(|k| crate::program::screen::prompt_reader(k).is_some())
            && self.notice_stands(pane, kind.as_deref()).await
    }

    /// `observe`; a screen verdict names the `was` it was reached from and is dropped when the
    /// pane has moved on while the screen was read.
    pub(super) async fn observe_from(
        &self,
        pane: &str,
        epoch: u64,
        was: Option<AgentState>,
        state: AgentState,
    ) {
        // A `done` whose screen shows the agent's own background shell is not a stop (#853).
        // Read before the lock; an unreadable screen leaves it unset.
        let bg_job = if matches!(state, AgentState::Done | AgentState::Idle) {
            crate::stuck::screen_of(self, pane)
                .await
                .is_some_and(|t| crate::stuck::background_shell(&t))
                .then_some(true)
        } else {
            None
        };
        let report = self.next_report.fetch_add(1, Ordering::Relaxed);
        let mut write = self.panes.write().await;
        let Some(l) = write.running(pane) else { return };
        if l.epoch != epoch || l.state == state || was.is_some_and(|w| w != l.state) {
            return;
        }
        let logged = self
            .publish(self.presence(Known::AgentState(AgentStateChanged {
                bg_job,
                session: Some(l.session.clone()),
                agent: l.agent.clone(),
                state,
            })))
            .await;
        write.apply(
            pane,
            PaneMove::Status {
                epoch,
                state,
                logged,
                seen: report,
            },
        );
        drop(write);
        self.seen.notify_waiters();
        self.wake.notify_one();
    }

    /// #853, #1221: reads the screen of each `claude` agent at rest again and records a changed
    /// background-job flag: a job ends without a state change, and the `agent.seen` of a
    /// restarted host says nothing of one. An unreadable screen, or a dialog over it, leaves
    /// the flag as it was.
    pub(crate) async fn background_jobs(&self, s: &State) {
        let rest = |state| matches!(state, AgentState::Idle | AgentState::Done);
        let panes: Vec<(String, u64, bool)> = self
            .panes
            .read()
            .agents()
            .filter(|(_, l)| rest(l.state))
            .filter_map(|(p, l)| {
                let a = s.agents.get(&l.agent)?;
                (a.kind.as_deref() == Some("claude")).then(|| (p.clone(), l.epoch, a.bg_job))
            })
            .collect();
        for (pane, epoch, was) in panes {
            let Some(job) = crate::stuck::screen_of(self, &pane)
                .await
                .filter(|t| !crate::program::screen::dialog_open(t))
                .map(|t| crate::stuck::background_shell(&t))
            else {
                continue;
            };
            if job == was {
                continue;
            }
            let write = self.panes.write().await;
            let Some(l) = write.running(&pane) else {
                continue;
            };
            if l.epoch != epoch || !rest(l.state) {
                continue;
            }
            self.publish(self.presence(Known::AgentState(AgentStateChanged {
                bg_job: job.then_some(true),
                session: Some(l.session.clone()),
                agent: l.agent.clone(),
                state: l.state,
            })))
            .await;
        }
    }

    /// Presence is push. If herdr goes away, restarts or speaks another protocol, presence
    /// retries with backoff; replica sync and delivery keep running meanwhile.
    pub(super) async fn presence_loop(self: Arc<Self>) {
        let mut wait = Duration::from_secs(1);
        loop {
            let started = Instant::now();
            if let Err(err) = self.presence_once().await {
                eprintln!("agent-fleet host: presence: {err:#}; again in {wait:?}");
            }
            if started.elapsed() > Duration::from_secs(60) {
                wait = Duration::from_secs(1);
            }
            tokio::time::sleep(wait).await;
            wait = backoff(wait);
        }
    }

    async fn presence_once(self: &Arc<Self>) -> Result<()> {
        let pong = herdr_call(&self.cfg.mux, "ping", json!({}))
            .await
            .inspect_err(|_| {
                self.mux_unreached(&self.cfg.mux.unreached(&self.cfg.session));
            })?;
        if pong["protocol"].as_u64() != Some(HERDR_PROTOCOL) {
            self.mux_unreached(
                "herdr speaks a protocol this agent-fleet build does not know. Update one of them.",
            );
            bail!(
                "herdr speaks protocol {} but this agent-fleet build knows {HERDR_PROTOCOL}; presence is off",
                pong["protocol"]
            );
        }
        self.recovered(Counted::Herdr, MUX_SUBJECT);
        self.watch_panes().await.inspect_err(|_| {
            let what = "The watch on herdr's panes stopped. It is started again.";
            self.failed(Counted::Herdr, "watch", what);
        })
    }

    async fn watch_panes(self: &Arc<Self>) -> Result<()> {
        let subs = json!([
            { "type": "pane.agent_detected" }, { "type": "pane.closed" },
            { "type": "pane.exited" }, { "type": "workspace.closed" }
        ]);
        let mut sub = herdr_subscribe(&self.cfg.mux, subs).await?;
        for (pane, epoch) in self.inventory().await? {
            self.watch_pane(pane, epoch);
        }
        self.recovered(Counted::Herdr, "watch");
        // Pushed events wake the loop; the slow re-read below reconciles what none announced
        // (a rename, an agent leaving its pane), as Orca's and tmux's polls always did.
        let every = SLOW;
        #[cfg(test)]
        let every = self.slow_reread.lock().unwrap().unwrap_or(every);
        let mut slow = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
        // One bad line or one failed lookup is logged and skipped.
        loop {
            let line = tokio::select! {
                l = sub.next_line() => match l? { Some(l) => Some(l), None => break },
                _ = slow.tick() => None,
                // A chat that was seated is announced by no event (#2707).
                _ = self.moving.seated.notified() => None,
            };
            let line = match line {
                Some(line) => line,
                None => {
                    let before: HashMap<String, u64> = {
                        let r = self.panes.read();
                        let ids: Vec<String> = r.ids().cloned().collect();
                        ids.into_iter()
                            .filter_map(|p| Some((p.clone(), r.running(&p)?.epoch)))
                            .collect()
                    };
                    let read = match self.inventory_keeping(true).await {
                        Ok(r) => {
                            self.recovered(Counted::Herdr, "pane re-read");
                            r
                        }
                        // One failed re-read skips a tick; the subscription stays.
                        Err(e) => {
                            let what =
                                "The regular re-read of herdr's panes failed. It is tried again.";
                            self.failed(Counted::Herdr, "pane re-read", what);
                            eprintln!("agent-fleet host: slow re-read: {e:#}; next tick");
                            continue;
                        }
                    };
                    for (pane, epoch) in read {
                        // A kept epoch has its watcher; a new generation needs one.
                        if before.get(&pane) != Some(&epoch) {
                            self.watch_pane(pane, epoch);
                        }
                    }
                    continue;
                }
            };
            let Ok(ev) = serde_json::from_str::<Value>(&line) else {
                let line = crate::cmdline::unlogged(&line);
                eprintln!("agent-fleet host: unreadable herdr event: {line}");
                continue;
            };
            let data = &ev["data"];
            let pane = data["pane_id"].as_str().unwrap_or_default().to_string();
            match ev["event"].as_str().unwrap_or_default() {
                "pane_agent_detected" => {
                    let target = json!({ "target": pane });
                    let server = self.cfg.mux.server().await.ok();
                    let got = herdr_call(&self.cfg.mux, "agent.get", target).await;
                    if got.is_ok() {
                        self.answered(&self.subject_of(&pane), PANE_UNREAD);
                    }
                    match got {
                        // Gone again before the read: nothing to bring up.
                        Ok(info) if running_agent(&info).is_none() => {}
                        Ok(info) => {
                            let epoch = self.agent_up(&pane, &info["agent"]).await;
                            self.note_server(&pane, server).await;
                            // At once: the loop's next look may be 15 s away.
                            if self.coordinator_pane().as_ref() == Some(&pane) {
                                self.note_coordinator();
                            }
                            self.watch_pane(pane, epoch);
                        }
                        Err(err) => {
                            self.failed(Counted::Herdr, self.subject_of(&pane), PANE_UNREAD);
                            eprintln!("agent-fleet host: agent in {pane}: {err}");
                        }
                    }
                }
                "pane_closed" | "pane_exited" => self.pane_close(&pane, "pane closed").await,
                "workspace_closed" => {
                    let ws = format!("{}:", data["workspace_id"].as_str().unwrap_or("?"));
                    let panes: Vec<String> = self
                        .panes
                        .read()
                        .ids()
                        .filter(|p| p.starts_with(&ws))
                        .cloned()
                        .collect();
                    for p in panes {
                        self.pane_close(&p, "workspace closed").await;
                    }
                }
                _ => {}
            }
        }
        bail!("herdr ended the event subscription")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::*;
    use std::sync::atomic::AtomicBool;

    /// #504: a new session in place (`/clear`) is a new `agent.up`, so a report sent for the
    /// old one is refused.
    #[tokio::test]
    async fn a_changed_session_opens_a_new_agent_up() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        host.agent_up("w:1", &agent_info("a", "idle", "1")).await;
        let session = || {
            host.view().unwrap().state.agents["agent:h/s/a"]
                .session
                .clone()
        };
        let before = session();
        let mut row = agent_info("a", "idle", "2");
        row["pane_id"] = json!("w:1");
        *fake.list.lock().unwrap() = vec![row];
        host.pane_shells().await.unwrap();
        assert_ne!(session(), before);
        // The fold hears it too: what was rung to the old conversation starts over.
        let log = std::fs::read_to_string(dir.path().join("spool.jsonl")).unwrap();
        assert!(log.contains("\"agent.cleared\""), "{log}");
        // The pane holds the new session too: its close is accepted.
        host.agent_down("w:1", "pane closed").await;
        let view = host.view().unwrap();
        assert!(!view.state.agents.contains_key("agent:h/s/a"));
    }

    /// #2227: the coordinator's chat in T3 Code is listed beside herdr's agents, stays while
    /// T3 Code does not answer, and goes only when its chat is archived.
    #[tokio::test]
    async fn a_seated_chat_is_the_coordinator_beside_herdrs_agents_until_it_is_archived() {
        let dir = tempfile::tempdir().unwrap();
        let answer = Arc::new(std::sync::Mutex::new("running"));
        let now = answer.clone();
        let (url, seen) = crate::mux::serve(move |_, _| match *now.lock().unwrap() {
            "shut" => None,
            status => Some(json!({"thread": {"status": status, "archived": status == "archived"}})),
        })
        .await;
        std::fs::write(dir.path().join("tok"), "tok\n").unwrap();
        let seat = json!({"version": 1, "attempt": "a", "state": "seated", "session": "s",
            "program": "claude", "url": url, "token_file": dir.path().join("tok"), "thread": "mcp:chat"});
        std::fs::write(crate::seat::path(dir.path()), seat.to_string()).unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let mut row = agent_info("a", "idle", "1");
        row["pane_id"] = json!("w:1");
        *fake.list.lock().unwrap() = vec![row];
        let up = || {
            let agents = host.view().unwrap().state.agents.clone();
            let mut up: Vec<String> = agents.keys().cloned().collect();
            up.sort();
            up
        };
        let both = ["agent:h/s/a", "agent:h/s/coordinator"];

        host.inventory().await.unwrap();
        assert_eq!(up(), both);
        // The chat is never asked for processes: that would be a failed read on every pass.
        assert!(!host.cfg.mux.has_processes("t3seat") && host.cfg.mux.has_processes("w:1"));
        let shells = host.pane_shells().await.unwrap();
        assert!(shells.iter().all(|(a, _)| a != "agent:h/s/coordinator"));

        *answer.lock().unwrap() = "shut";
        host.inventory().await.unwrap();
        assert_eq!(up(), both, "away is not gone");
        let get = json!({ "target": "t3seat" });
        let got = herdr_call(&host.cfg.mux, "agent.get", get.clone())
            .await
            .unwrap();
        assert_eq!(got["agent"]["agent_status"], "unknown");

        // An unreadable file changes nothing.
        let file = std::fs::read(crate::seat::path(dir.path())).unwrap();
        std::fs::write(crate::seat::path(dir.path()), "{").unwrap();
        host.inventory().await.unwrap();
        assert_eq!(up(), both);
        std::fs::write(crate::seat::path(dir.path()), file).unwrap();

        // The chat is only read.
        for method in [
            "agent.prompt",
            "pane.send_input",
            "pane.close",
            "agent.rename",
        ] {
            let target = json!({ "target": "t3seat", "pane_id": "t3seat", "text": "x" });
            let refused = herdr_call(&host.cfg.mux, method, target).await;
            assert!(refused.is_err(), "{method}");
        }
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .all(|(tool, _)| tool == "t3_thread_read"),
            "nothing but reads reached T3 Code"
        );

        *answer.lock().unwrap() = "archived";
        host.inventory().await.unwrap();
        assert_eq!(up(), ["agent:h/s/a"]);
        assert!(herdr_call(&host.cfg.mux, "agent.get", get).await.is_err());
    }

    /// #2193: a taken chat is an agent with no processes, so `kill` and disk relief find
    /// nothing of it, and nothing but reads reaches its server.
    #[tokio::test]
    async fn a_taken_chat_is_an_agent_with_no_process() {
        let dir = tempfile::tempdir().unwrap();
        let (url, seen) = crate::mux::serve(|_, _| {
            Some(json!({"thread": {"status": "completed", "archived": false}}))
        })
        .await;
        std::fs::write(dir.path().join("tok"), "tok\n").unwrap();
        let chats = json!({"version": 1, "chats": [{"name": "mine", "session": "s",
            "program": "claude", "url": url, "token_file": dir.path().join("tok"),
            "thread": "mcp:mine"}]});
        std::fs::write(dir.path().join("taken-chats.json"), chats.to_string()).unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let mut row = agent_info("a", "idle", "1");
        row["pane_id"] = json!("w:1");
        *fake.list.lock().unwrap() = vec![row];

        host.inventory().await.unwrap();
        assert!(
            host.view()
                .unwrap()
                .state
                .agents
                .contains_key("agent:h/s/mine")
        );
        assert!(!host.cfg.mux.has_processes("t3chat-mine"));
        let shells = host.pane_shells().await.unwrap();
        assert!(
            shells.iter().all(|(a, _)| a != "agent:h/s/mine"),
            "{shells:?}"
        );
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .all(|(tool, _)| tool == "t3_thread_read")
        );
    }

    /// A host that lists the chat `mine`, with the lead `agent:h/s/a` in a pane. `role` makes
    /// it a lead, in the hub too or only in the host's own log.
    async fn with_a_taken_chat(dir: &Path, hub: bool, role: Option<bool>) -> Arc<Host> {
        let (url, _) = crate::mux::serve(|_, _| {
            Some(json!({"thread": {"status": "completed", "archived": false}}))
        })
        .await;
        std::fs::write(dir.join("tok"), "tok\n").unwrap();
        let chat = json!({"name": "mine", "session": "s", "program": "claude", "url": url,
            "token_file": dir.join("tok"), "thread": "mcp:mine", "repo": "o/r",
            "profile": "implementer", "lead": "agent:h/s/a", "cwd": "/w"});
        let file = crate::mux::taken::path(dir);
        std::fs::write(&file, json!({"version": 1, "chats": [chat]}).to_string()).unwrap();
        let (host, fake) = match hub {
            true => fake_host_with_hub(dir).await,
            false => {
                let (host, fake, _) = fake_host(dir, "idle", "claude", ("> ", true)).await;
                (host, fake)
            }
        };
        let mut row = agent_info("a", "idle", "1");
        row["pane_id"] = json!("w:1");
        *fake.list.lock().unwrap() = vec![row];
        if let Some(in_the_hub) = role {
            let by = Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            };
            let role = Known::AgentRole(crate::event::AgentRole {
                agent: "agent:h/s/a".into(),
                level: Some(crate::event::Level::RootCoordinator),
                lead: None,
                domain: None,
            });
            if in_the_hub {
                let role = Envelope::new(by.clone(), "p", role.clone());
                host.client.write(&role).await.unwrap();
            }
            put(&host, by, role);
        }
        host
    }

    /// #2193: a taken chat is up and adopted in one pass, and goes down as released once the
    /// file names it no more.
    #[tokio::test]
    async fn a_taken_chat_is_adopted_in_the_pass_that_lists_it_and_released_from_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let host = with_a_taken_chat(dir.path(), true, Some(true)).await;
        host.inventory().await.unwrap();
        let s = host.view().unwrap().state.clone();
        assert!(
            s.adopted("agent:h/s/mine"),
            "{:?}",
            s.spawn_of("agent:h/s/mine")
        );
        let sp = s.spawn_of("agent:h/s/mine").unwrap();
        assert!(sp.request.in_place && sp.request.worktree.is_none());

        let none = json!({"version": 1, "chats": []}).to_string();
        std::fs::write(crate::mux::taken::path(dir.path()), none).unwrap();
        host.inventory().await.unwrap();
        let s = host.view().unwrap().state.clone();
        assert!(!s.agents.contains_key("agent:h/s/mine"));
        let downs = logged(&host, |e| match &e.body {
            Body::Known(Known::AgentDown(d)) => d.reason.clone(),
            _ => None,
        });
        assert_eq!(downs, ["released"]);
    }

    fn writes_of_adoptions(host: &Host) -> usize {
        let n = host.n.write_failures.load(Ordering::Relaxed);
        usize::try_from(n).unwrap()
    }

    #[tokio::test]
    async fn an_adoption_this_host_knows_to_be_refused_is_never_sent_and_is_said() {
        let dir = tempfile::tempdir().unwrap();
        // The chat's lead has no role.
        let host = with_a_taken_chat(dir.path(), true, None).await;
        for _ in 0..3 {
            host.inventory().await.unwrap();
        }
        assert_eq!(writes_of_adoptions(&host), 0);
        let said = host.refused_adoption_errors();
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].subject, "mine");
    }

    #[tokio::test]
    async fn an_adoption_only_the_hub_refuses_is_sent_once() {
        let dir = tempfile::tempdir().unwrap();
        let host = with_a_taken_chat(dir.path(), true, Some(false)).await;
        for _ in 0..3 {
            host.inventory().await.unwrap();
        }
        assert_eq!(writes_of_adoptions(&host), 1);
        assert_eq!(host.refused_adoption_errors().len(), 1);
        // As `--take` does after the refusal: the entry is taken out, and it is said no more.
        let none = json!({"version": 1, "chats": []}).to_string();
        std::fs::write(crate::mux::taken::path(dir.path()), none).unwrap();
        assert!(host.refused_adoption_errors().is_empty());
    }

    #[tokio::test]
    async fn an_adoption_is_not_spooled_while_the_hub_is_away() {
        let dir = tempfile::tempdir().unwrap();
        let host = with_a_taken_chat(dir.path(), false, Some(false)).await;
        for _ in 0..3 {
            host.inventory().await.unwrap();
        }
        let spool = std::fs::read_to_string(dir.path().join("spool.jsonl")).unwrap();
        assert!(spool.contains("agent.up"), "{spool}");
        assert!(!spool.contains("agent.adopted"), "{spool}");
    }

    /// #2225, #2227: of the chat, only T3 Code's own word proves a close, and another server
    /// of the agents' multiplexer says nothing about it.
    #[tokio::test]
    async fn a_chat_is_listed_until_t3code_says_it_is_over() {
        let dir = tempfile::tempdir().unwrap();
        let answer = Arc::new(std::sync::Mutex::new("idle"));
        let now = answer.clone();
        let (url, _) = crate::mux::serve(move |_, _| match *now.lock().unwrap() {
            "shut" => None,
            status => Some(json!({"thread": {"status": status, "archived": status == "archived"}})),
        })
        .await;
        std::fs::write(dir.path().join("tok"), "tok\n").unwrap();
        let seat = json!({"version": 1, "attempt": "a", "state": "seated", "session": "s",
            "program": "claude", "url": url, "token_file": dir.path().join("tok"),
            "thread": "mcp:chat"});
        std::fs::write(crate::seat::path(dir.path()), seat.to_string()).unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        fake.list.lock().unwrap().clear();
        let up = || {
            let state = host.view().unwrap().state.clone();
            state.agents.contains_key("agent:h/s/coordinator")
        };
        let mux = &host.cfg.mux;
        host.inventory().await.unwrap();
        assert!(up());

        // The agents' server is another one than the one noted: the chat goes on.
        host.pane_servers
            .lock()
            .unwrap()
            .insert("t3seat".into(), crate::mux::ServerId::other());
        host.inventory().await.unwrap();
        assert!(up());

        assert!(mux.lists("t3seat").await.unwrap());
        *answer.lock().unwrap() = "shut";
        assert!(mux.lists("t3seat").await.is_err(), "silent proves nothing");
        *answer.lock().unwrap() = "archived";
        assert!(!mux.lists("t3seat").await.unwrap());
        // With no chat seated nobody says the last one is over.
        std::fs::remove_file(crate::seat::path(dir.path())).unwrap();
        assert!(mux.lists("t3seat").await.is_err());
    }

    /// #2227: a T3 Code that stays silent is said in the host's report, and from there by
    /// `doctor` and `ps`; the first answer takes it back.
    #[tokio::test]
    async fn a_t3code_silent_for_long_is_said_and_taken_back_when_it_answers() {
        let dir = tempfile::tempdir().unwrap();
        let refuses = Arc::new(AtomicBool::new(false));
        let now = refuses.clone();
        // No answer to the stub is an error reply: T3 Code is up and refuses.
        let (url, _) = crate::mux::serve(move |_, _| {
            (!now.load(Ordering::Relaxed)).then(|| json!({"thread": {"status": "idle"}}))
        })
        .await;
        std::fs::write(dir.path().join("tok"), "tok\n").unwrap();
        let seated_at = |url: &str| {
            let seat = json!({"version": 1, "attempt": "a", "state": "seated", "session": "s",
                "program": "claude", "url": url, "token_file": dir.path().join("tok"),
                "thread": "mcp:chat"});
            std::fs::write(crate::seat::path(dir.path()), seat.to_string()).unwrap();
        };
        // Nothing listens there: T3 Code is closed.
        seated_at("http://127.0.0.1:1");
        let (host, _fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let report = || async {
            host.inventory().await.unwrap();
            let health = json!({"host": "h", "disk_free": 1, "disk_total": 2, "agents": 1,
                "stats": host.stats()});
            let health = serde_json::from_value(health).unwrap();
            host.publish(host.presence(Known::HostHealth(health))).await;
            let state = host.view().unwrap().state.clone();
            let now = Utc::now();
            let found = crate::doctor::findings(&state, now);
            let said = found.into_iter().find(|f| f.kind == "away");
            let said = said.map(|f| f.detail);
            if let Some(words) = &said {
                assert!(crate::ui::hosts(&state, now).contains(words.as_str()));
            }
            said
        };
        // The limit instead of a wait: silent for less than it, then for longer.
        let not_long = || host.cfg.mux.set_away_after(Duration::MAX);
        let long = || host.cfg.mux.set_away_after(Duration::ZERO);
        not_long();
        assert_eq!(report().await, None, "a restart of the app is not said");
        long();
        assert_eq!(report().await.as_deref(), Some(crate::state::AWAY));
        seated_at(&url);
        assert_eq!(report().await, None);

        refuses.store(true, Ordering::Relaxed);
        not_long();
        assert_eq!(report().await, None);
        long();
        assert_eq!(report().await.as_deref(), Some(crate::state::AWAY_REFUSED));
        refuses.store(false, Ordering::Relaxed);
        assert_eq!(report().await, None);

        // T3 Code is open, and the fleet has no token to ask it with.
        std::fs::remove_file(dir.path().join("tok")).unwrap();
        not_long();
        assert_eq!(report().await, None);
        long();
        assert_eq!(report().await.as_deref(), Some(crate::state::AWAY_REFUSED));
    }

    /// #548: an `agent.up` that could not be written after a session change is written later.
    #[tokio::test]
    async fn a_session_change_is_published_even_if_the_first_write_fails() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        host.agent_up("w:1", &agent_info("a", "idle", "1")).await;
        let session = || {
            host.view().unwrap().state.agents["agent:h/s/a"]
                .session
                .clone()
        };
        let before = session();
        let mut row = agent_info("a", "idle", "2");
        row["pane_id"] = json!("w:1");
        *fake.list.lock().unwrap() = vec![row];
        break_writes(dir.path(), true);
        host.pane_shells().await.unwrap();
        break_writes(dir.path(), false);
        host.pane_shells().await.unwrap();
        assert_ne!(session(), before);
    }

    /// #504: a watcher of an older generation that finds its pane empty takes nobody down.
    #[tokio::test]
    async fn an_old_watch_does_not_take_a_newer_agent_down() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, old) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "idle" });
        host.agent_up("w:1", &info).await;
        *fake.left.lock().unwrap() = true;
        host.watch("w:1", old).await.unwrap();
        assert!(host.panes.lock().unwrap().contains_key("w:1"));
    }

    #[tokio::test]
    async fn a_newer_agent_in_the_pane_retires_the_old_watcher() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, old) = host_on_fake(dir.path(), "working").await;
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "working" });
        let new = host.agent_up("w:1", &info).await;
        assert!(new > old);
        assert!(!host.current("w:1", old) && host.current("w:1", new));
    }

    /// #455 part 3: the host's `agent.state` and `agent.down` name the session it is about, so
    /// the fold refuses either for a later one.
    #[tokio::test]
    async fn the_hosts_state_and_down_name_the_agents_session() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "idle").await;
        let session = host.view().unwrap().state.agents["agent:h/s/a"]
            .session
            .clone();
        assert!(!session.is_empty());
        let last = |host: &Host| host.replica.lock().unwrap().all().unwrap().pop().unwrap();
        let epoch = host.panes.lock().unwrap()["w:1"].epoch();
        host.observe("w:1", epoch, AgentState::Working).await;
        match last(&host).body {
            Body::Known(Known::AgentState(d)) => assert_eq!(d.session.as_deref(), Some(&*session)),
            b => panic!("{b:?}"),
        }
        host.agent_down("w:1", "agent left the pane").await;
        match last(&host).body {
            Body::Known(Known::AgentDown(d)) => assert_eq!(d.session.as_deref(), Some(&*session)),
            b => panic!("{b:?}"),
        }
    }

    /// #853: a `done` whose screen shows the agent's own background shell says so; without one,
    /// and for any other state, the field stays unset.
    #[tokio::test]
    async fn a_done_with_a_background_shell_on_screen_carries_bg_job() {
        let box_ = "─".repeat(40);
        let screen = |footer: &str| format!("⏺ Started it.\n\n{box_}\n❯ \n{box_}\n  {footer}\n");
        let sent = |host: &Host| match host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .pop()
            .unwrap()
            .body
        {
            Body::Known(Known::AgentState(d)) => d.bg_job,
            b => panic!("{b:?}"),
        };
        for (footer, state, want) in [
            (
                "bypass permissions on · 1 shell still running",
                AgentState::Done,
                Some(true),
            ),
            ("bypass permissions on", AgentState::Done, None),
            (
                "bypass permissions on · 1 shell still running",
                AgentState::Working,
                None,
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (host, _fake, _) = host_on_fake_prog(
                dir.path(),
                "idle",
                "FYI",
                0,
                "claude",
                (&screen(footer), false),
            )
            .await;
            let epoch = host.panes.lock().unwrap()["w:1"].epoch();
            host.observe("w:1", epoch, state).await;
            assert_eq!(sent(&host), want, "{footer} {state:?}");
        }
    }

    /// #1221: the flag follows the screen while the agent rests: cleared when the job ends
    /// with no state change, set again when it was lost, left alone on an unreadable screen.
    #[tokio::test]
    async fn a_resting_agents_background_job_flag_follows_its_screen() {
        let box_ = "─".repeat(40);
        let screen = |footer: &str| format!("⏺ Started it.\n\n{box_}\n❯ \n{box_}\n  {footer}\n");
        let running = screen("bypass permissions on · 1 shell still running");
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) =
            host_on_fake_prog(dir.path(), "idle", "FYI", 0, "claude", (&running, false)).await;
        let epoch = host.panes.lock().unwrap()["w:1"].epoch();
        host.observe("w:1", epoch, AgentState::Done).await;
        let pass = async || {
            let state = host.view().unwrap().state.clone();
            host.background_jobs(&state).await;
            host.view().unwrap().state.agents["agent:h/s/a"].bg_job
        };
        assert!(pass().await);
        *fake.screen.lock().unwrap() = screen("bypass permissions on");
        assert!(!pass().await, "the job ended and the agent stayed done");
        // As after `agent.seen`: the record says no job while the screen shows one.
        *fake.screen.lock().unwrap() = running.clone();
        assert!(pass().await);
        *fake.unreadable.lock().unwrap() = true;
        *fake.screen.lock().unwrap() = screen("bypass permissions on");
        assert!(pass().await, "an unreadable screen changes nothing");
    }

    /// #455: an agent this host let go of in the pane is born again, even while the hub has
    /// it up there (its `agent.down` still in flight).
    #[tokio::test]
    async fn an_agent_back_in_a_pane_this_host_let_go_is_born_again() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "idle").await;
        let hub = host.view().unwrap().state.clone();
        host.panes.lock().unwrap().remove("w:1");
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "working" });
        host.agent_listed("w:1", &info, Some(&hub), Instant::now())
            .await;
        assert_eq!(types(&host).last().unwrap(), "agent.up");
    }

    /// #455: a re-listing is the heartbeat of the session the hub itself has for the agent in
    /// that pane. The hub lacking the agent (its log replaced, an `agent.up` refused) or its
    /// session, an unknown hub, another program, another pane, or a detection: a birth.
    #[tokio::test]
    async fn a_relisted_agent_is_seen_in_the_hubs_session_not_born_again() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "idle").await;
        let hub = host.view().unwrap().state.clone();
        let session = hub.agents["agent:h/s/a"].session.clone();
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "working" });
        host.agent_listed("w:1", &info, Some(&hub), Instant::now())
            .await;
        assert_eq!(types(&host).last().unwrap(), "agent.seen");
        let s = host.view().unwrap().state.clone();
        assert_eq!(s.agents["agent:h/s/a"].session, session);
        assert_eq!(s.agents["agent:h/s/a"].state, AgentState::Working);
        let mut no_session = hub.clone();
        no_session
            .agents
            .get_mut("agent:h/s/a")
            .unwrap()
            .session
            .clear();
        let codex = json!({ "name": "a", "agent": "codex", "agent_status": "idle" });
        for (why, pane, info, hub) in [
            ("the hub lost it", "w:1", &info, Some(&State::default())),
            ("an older build's state", "w:1", &info, Some(&no_session)),
            ("no word from the hub", "w:1", &info, None),
            ("another program", "w:1", &codex, Some(&hub)),
            ("another pane", "w:2", &info, Some(&hub)),
        ] {
            let before = types(&host).len();
            host.agent_listed(pane, info, hub, Instant::now()).await;
            let t = types(&host);
            assert_eq!(t[before..], ["agent.up"], "{why}");
        }
        // A detection (`agent_up`) is always a birth.
        host.agent_up("w:1", &info).await;
        assert_eq!(types(&host).last().unwrap(), "agent.up");
    }

    fn up_session(host: &Host) -> Option<String> {
        host.view()
            .unwrap()
            .state
            .agents
            .get("agent:h/s/a")
            .map(|a| a.session.clone())
    }

    /// #502: a clock stepped back would mint an `agent.up` older than the session the id has. The
    /// birth is numbered after it, so the fold takes it and the pane speaks for it.
    #[tokio::test]
    async fn a_birth_under_a_stepped_back_clock_still_takes_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "idle").await;
        let mut ahead = replacement(&host, "w:1");
        ahead.id = ulid::Ulid::from_parts((1 << 48) - 1, 1).to_string();
        host.replica.lock().unwrap().append(&ahead).unwrap();
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "idle" });
        host.born_again("w:1", &info).await;
        let session = up_session(&host).unwrap();
        assert!(older(&ahead.id, &session), "{session}");
        assert_eq!(host.panes.read().running("w:1").unwrap().session, session);
    }

    /// #725: a pane rename herdr never pushed an event for is seen within one slow tick.
    #[tokio::test]
    async fn a_rename_with_no_pushed_event_is_seen_on_the_slow_tick() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        *fake.list.lock().unwrap() = vec![a_listed()];
        let task = tokio::spawn(host.clone().presence_loop());
        let up = |id: &str| host.view().unwrap().state.agents.contains_key(id);
        let wait = async |id: &str| {
            for _ in 0..100 {
                if up(id) {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            false
        };
        assert!(wait("agent:h/s/a").await);
        // Past the start-up inventory, so only the slow re-read can see what changes now.
        while *fake.list_calls.lock().unwrap() < 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        let mut renamed = a_listed();
        renamed["name"] = json!("b");
        *fake.list.lock().unwrap() = vec![renamed];
        assert!(wait("agent:h/s/b").await, "the slow re-read saw the rename");
        task.abort();
    }

    /// #725: a slow re-read answered with no agents list decides nothing: the agent stays up and
    /// the subscription survives to see the next good answer.
    #[tokio::test]
    async fn a_malformed_slow_answer_takes_no_agent_down() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        *fake.list.lock().unwrap() = vec![a_listed()];
        let task = tokio::spawn(host.clone().presence_loop());
        while *fake.list_calls.lock().unwrap() < 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        let seen = *fake.list_calls.lock().unwrap();
        *fake.list_bare.lock().unwrap() = true;
        // Several slow ticks answered `{}`.
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            *fake.list_calls.lock().unwrap() >= seen + 3,
            "the slow tick kept reading"
        );
        assert!(
            host.view().unwrap().state.agents["agent:h/s/a"]
                .pane
                .is_some()
        );
        assert!(up_session(&host).is_some());
        assert!(!task.is_finished(), "presence_loop is still running");
        *fake.list_bare.lock().unwrap() = false;
        task.abort();
    }

    /// #725: readers of the pane list within the TTL share one `agent.list` call; past it, a new one.
    #[tokio::test]
    async fn the_list_is_read_once_within_its_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        *fake.list.lock().unwrap() = vec![a_listed()];
        let calls = || *fake.list_calls.lock().unwrap();
        let ttl = Duration::from_millis(300);
        host.agent_list(ttl).await.unwrap();
        host.agent_list(ttl).await.unwrap();
        assert_eq!(calls(), 1, "the second read is the first's answer");
        tokio::time::sleep(ttl).await;
        host.agent_list(ttl).await.unwrap();
        assert_eq!(calls(), 2, "an answer past its TTL is asked again");
    }

    /// A pane that vanishes is taken down for its own incarnation only:
    /// never for the replacement the fold has up elsewhere.
    #[tokio::test]
    async fn a_gone_pane_does_not_take_the_replacement_down() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "idle").await;
        let newer = replacement(&host, "w:8");
        host.replica.lock().unwrap().append(&newer).unwrap();
        fake.list.lock().unwrap().clear();
        host.inventory().await.unwrap();
        assert_eq!(up_session(&host).as_deref(), Some(newer.id.as_str()));
    }

    /// A birth that could not be written leaves the pane speaking for the session it had.
    #[tokio::test]
    async fn an_unwritten_birth_keeps_the_panes_session() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "idle").await;
        let before = up_session(&host).unwrap();
        host.panes.lock().unwrap().remove("w:1");
        let spool = dir.path().join("spool.jsonl");
        let _ = std::fs::remove_file(&spool);
        std::fs::create_dir(&spool).unwrap();
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "idle" });
        host.agent_up("w:1", &info).await;
        assert_eq!(host.panes.read().running("w:1").unwrap().session, before);
    }

    /// What the pane reports after a sighting is of the hub's session, so the fold takes it.
    #[tokio::test]
    async fn a_relisted_panes_reports_land() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "idle").await;
        let hub = host.view().unwrap().state.clone();
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "idle" });
        let epoch = host
            .agent_listed("w:1", &info, Some(&hub), Instant::now())
            .await;
        host.observe("w:1", epoch, AgentState::Working).await;
        let state = host.view().unwrap().state.agents["agent:h/s/a"].state;
        assert_eq!(state, AgentState::Working);
        host.agent_down("w:1", "pane closed").await;
        assert_eq!(up_session(&host), None);
    }

    /// #711: `agent-fleet rename` renames the herdr pane, and the host's record of the pane
    /// takes the new id in place: the same session, no new `agent.up`.
    #[tokio::test]
    async fn a_rename_renames_the_herdr_pane_and_keeps_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "idle").await;
        let running = |host: &Host| match host.panes.lock().unwrap().get("w:1") {
            Some(Pane::Agent(l)) => (l.agent.clone(), l.session.clone()),
            other => panic!("{other:?}"),
        };
        let (_, session) = running(&host);
        let ev = |actor: &str, kind, body| {
            Envelope::new(
                Actor {
                    kind,
                    id: actor.into(),
                },
                "p",
                body,
            )
            .into_event()
        };
        let mut state = State::default();
        state.apply(&ev(
            "host:h",
            ActorKind::Host,
            Known::AgentUp(AgentUp {
                agent: "agent:h/s/a".into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: Some("w:1".into()),
            }),
        ));
        state.follows_renames("h");
        state.apply(&ev(
            "agent:h/s/a",
            ActorKind::Agent,
            Known::AgentRenamed(AgentRenamed {
                agent: "agent:h/s/new".into(),
                pane: "w:1".into(),
                from: Some("agent:h/s/a".into()),
                rule: crate::state::RENAME.into(),
                prev: None,
            }),
        ));
        assert_eq!(
            state.renamed_to("agent:h/s/a").map(String::as_str),
            Some("agent:h/s/new")
        );
        let saved = Session {
            id: "s-1".into(),
            kind: "claude".into(),
        };
        host.sessions
            .lock()
            .unwrap()
            .insert("agent:h/s/a".into(), saved.clone());
        // herdr refuses first: the record still takes the new id, and herdr is asked again only
        // `RENAME_RETRY` later.
        *fake.refuse_rename.lock().unwrap() = true;
        let mut failed = HashMap::new();
        host.renamed(&state, &mut failed).await;
        assert_eq!(
            running(&host),
            ("agent:h/s/new".to_string(), session.clone())
        );
        assert_eq!(
            host.sessions.lock().unwrap().get("agent:h/s/new"),
            Some(&saved),
            "the saved session moves with it"
        );
        *fake.refuse_rename.lock().unwrap() = false;
        host.renamed(&state, &mut failed).await;
        assert_eq!(fake.renames.lock().unwrap().len(), 1, "not before the wait");
        let past = Instant::now().checked_sub(RENAME_RETRY).unwrap();
        failed.insert("w:1".into(), past);
        host.renamed(&state, &mut failed).await;
        host.renamed(&state, &mut failed).await;
        let new = ("w:1".to_string(), "new".to_string());
        assert_eq!(
            *fake.renames.lock().unwrap(),
            [new.clone(), new],
            "retried once after the wait, then done"
        );
        assert!(failed.is_empty());
        assert_eq!(running(&host), ("agent:h/s/new".to_string(), session));
        assert!(!types(&host).contains(&"agent.down".to_string()));
    }

    /// #795, #1503: the agent's own workspace, still labelled with the old name, takes the new
    /// name with the pane, a shell beside it or not. One shared with another agent, or labelled
    /// by hand, keeps its label, and the reason is given.
    #[tokio::test]
    async fn a_rename_relabels_the_agents_own_workspace_only() {
        let pane = |id: &str, ws: &str, agent: Value| json!({ "pane_id": id, "workspace_id": ws, "agent": agent, "agent_status": "idle" });
        let own = || pane("w:1", "w", "claude".into());
        let shell = || json!({ "pane_id": "w:2", "workspace_id": "w", "agent_status": "unknown" });
        // As herdr lists a named pane whose agent left.
        let left = || pane("w:3", "w", Value::Null);
        let other = || pane("w:4", "w", "codex".into());
        let elsewhere = || pane("x:1", "x", "codex".into());
        for (label, panes, want) in [
            ("a", vec![own(), elsewhere()], Ok("new")),
            ("a #12", vec![own()], Ok("new #12")),
            ("a", vec![own(), shell(), left()], Ok("new")),
            (
                "a",
                vec![own(), shell(), other()],
                Err("another agent is in it, in pane w:4"),
            ),
            ("mine", vec![own()], Err("someone chose it")),
            ("mine", vec![own(), shell()], Err("someone chose it")),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (host, fake, _) = host_on_fake(dir.path(), "idle").await;
            fake.workspaces
                .lock()
                .unwrap()
                .insert("w".into(), label.into());
            *fake.bare.lock().unwrap() = panes.clone();
            match (
                label_move(&host.cfg.mux, "w:1", "a", "new").await.unwrap(),
                want,
            ) {
                (Some(LabelMove::Relabel { workspace, label }), Ok(want)) => {
                    assert_eq!((workspace.as_str(), label.as_str()), ("w", want));
                }
                (Some(LabelMove::Keep(why)), Err(want)) => {
                    assert!(
                        why.contains(want) && why.contains(&format!("`{label}`")),
                        "{why}"
                    );
                }
                (got, _) => panic!("{label} with {panes:?}: {got:?}"),
            }
            let ev = |actor: &str, kind, body| {
                Envelope::new(
                    Actor {
                        kind,
                        id: actor.into(),
                    },
                    "p",
                    body,
                )
                .into_event()
            };
            let mut state = State::default();
            state.apply(&ev(
                "host:h",
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: "agent:h/s/a".into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: Some("w:1".into()),
                }),
            ));
            state.follows_renames("h");
            state.apply(&ev(
                "agent:h/s/a",
                ActorKind::Agent,
                Known::AgentRenamed(AgentRenamed {
                    agent: "agent:h/s/new".into(),
                    pane: "w:1".into(),
                    from: Some("agent:h/s/a".into()),
                    rule: crate::state::RENAME.into(),
                    prev: None,
                }),
            ));
            let mut failed = HashMap::new();
            host.renamed(&state, &mut failed).await;
            let want: Vec<(String, String)> = want
                .ok()
                .map(|l| ("w".to_string(), l.to_string()))
                .into_iter()
                .collect();
            assert_eq!(
                *fake.ws_renames.lock().unwrap(),
                want,
                "{label} with {panes:?}"
            );
            assert!(failed.is_empty());
            if !want.is_empty() {
                let again = label_move(&host.cfg.mux, "w:1", "a", "new").await.unwrap();
                assert_eq!(again, None, "it has the new name already");
            }
        }
    }

    #[test]
    fn only_a_spawn_made_label_follows_a_rename() {
        assert_eq!(relabelled("a", "a", "b").as_deref(), Some("b"));
        assert_eq!(relabelled("a #7", "a", "b").as_deref(), Some("b #7"));
        assert_eq!(relabelled("a #", "a", "b"), None);
        assert_eq!(relabelled("a #x", "a", "b"), None);
        assert_eq!(relabelled("ab", "a", "b"), None);
        assert_eq!(relabelled("my a", "a", "b"), None);
    }

    /// A rename in one pane takes down that pane's incarnation of the old name, not a newer one.
    #[tokio::test]
    async fn a_rename_does_not_down_a_newer_incarnation_of_the_old_name() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "idle").await;
        let newer = replacement(&host, "w:8");
        host.replica.lock().unwrap().append(&newer).unwrap();
        let info = json!({ "name": "b", "agent": "claude", "agent_status": "idle" });
        host.adopted("w:1", &info).await;
        assert_eq!(up_session(&host).as_deref(), Some(newer.id.as_str()));
    }

    /// #455: a re-listing is the heartbeat of the session the hub itself has for the agent in
    /// that pane. The hub lacking the agent (its log replaced, an `agent.up` refused) or its
    /// session, an unknown hub, another program, another pane, or a detection: a birth.
    #[tokio::test]
    async fn closing_an_old_pane_does_not_down_the_agent_alive_in_a_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "idle" });
        host.agent_up("w:2", &info).await; // the same agent, now in another pane
        host.agent_down("w:1", "gone from herdr").await;
        assert!(
            !types(&host).contains(&"agent.down".to_string()),
            "{:?}",
            types(&host)
        );
        host.agent_down("w:2", "pane closed").await;
        assert!(types(&host).contains(&"agent.down".to_string()));
    }

    /// #402: the agent left before the watch subscribed; the catch-up read finds the named pane
    /// at its shell, which is no idle agent.
    #[tokio::test]
    async fn a_watch_that_finds_the_pane_at_its_shell_takes_the_agent_down() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, epoch) = host_on_fake(dir.path(), "idle").await;
        *fake.left.lock().unwrap() = true;
        // Bounded: without the fix the watch waits on its subscription forever.
        tokio::time::timeout(Duration::from_secs(5), host.watch("w:1", epoch))
            .await
            .expect("the watch returns once it finds the pane at its shell")
            .unwrap();
        assert!(types(&host).contains(&"agent.down".to_string()));
        assert!(
            matches!(
                host.panes.lock().unwrap().get("w:1"),
                Some(Pane::Left { .. })
            ),
            "the shell stays known, with no agent running in it"
        );
    }

    /// #201: herdr drops an agent's name when the agent restarts in its pane; the host used to
    /// log the next one as the pane id (`agent:h/s/w:1`), a different agent with no record.
    #[tokio::test]
    async fn a_restart_in_the_pane_keeps_the_agents_name_and_logs_the_rule() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "working").await;
        host.agent_down("w:1", "agent left the pane").await;
        let nameless = json!({ "agent": "claude", "agent_status": "idle" });
        host.agent_up("w:1", &nameless).await;
        assert!(
            host.panes
                .lock()
                .unwrap()
                .get("w:1")
                .is_some_and(|l| l.agent() == "agent:h/s/a")
        );
        let renamed: Vec<_> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.body {
                Body::Known(Known::AgentRenamed(r)) => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(renamed.len(), 1, "{renamed:?}");
        assert_eq!(
            (renamed[0].agent.as_str(), renamed[0].rule.as_str()),
            ("agent:h/s/a", "pane-name-memory")
        );
        // herdr gets its name back, so `herdr agent list` and the fleet agree
        assert_eq!(*fake.renames.lock().unwrap(), [("w:1".into(), "a".into())]);
    }

    #[tokio::test]
    async fn a_closed_pane_forgets_its_name_and_an_unnamed_pane_never_had_one() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "working").await;
        host.agent_down("w:1", "pane closed").await;
        let nameless = json!({ "agent": "claude", "agent_status": "idle" });
        host.agent_up("w:1", &nameless).await;
        host.agent_up("w:9", &nameless).await;
        let panes = host.panes.lock().unwrap();
        assert_eq!(panes["w:1"].agent(), "agent:h/s/w:1");
        assert_eq!(panes["w:9"].agent(), "agent:h/s/w:9");
        assert!(fake.renames.lock().unwrap().is_empty());
        assert!(!types(&host).contains(&"agent.renamed".to_string()));
    }

    /// herdr 0.9.5's `agent.list` entry for a claude it restored after a restart: running, with
    /// its session, and no `name` (#404). Verbatim but for the paths, titles and ids.
    const RESTORED: &str = r#"{"agent":"claude","agent_session":{"agent":"claude","kind":"id","source":"herdr:claude","value":"00000000-0000-4000-8000-000000000404"},"agent_status":"idle","cwd":"…","focused":false,"foreground_cwd":"…","pane_id":"w:7","revision":3,"state_change_seq":12,"tab_id":"w:t7","terminal_id":"term_0","terminal_title":"…","terminal_title_stripped":"…","workspace_id":"w"}"#;

    /// The same pane back at its shell: no `agent` key, the last session kept (herdr 0.9.5).
    const RESTORED_AT_SHELL: &str = r#"{"agent_session":{"agent":"claude","kind":"id","source":"herdr:claude","value":"00000000-0000-4000-8000-000000000404"},"agent_status":"unknown","cwd":"…","focused":false,"foreground_cwd":"…","interactive_ready":true,"pane_id":"w:7","revision":0,"state_change_seq":5,"tab_id":"w:t7","terminal_id":"term_0","terminal_title":"…","terminal_title_stripped":"…","workspace_id":"w"}"#;

    /// herdr 0.9.5's `agent.get` for a named pane back at its shell, verbatim from #402.
    const AT_SHELL_402: &str = r#"{"agent":{"agent_status":"idle","cwd":"…","focused":false,"foreground_cwd":"…","name":"coordinator","pane_id":"w51:p1","revision":9,"terminal_title":"…","workspace_id":"w51"},"type":"agent_info"}"#;

    /// #743: a handoff of a sub-agent's lead repoints its role, not its spawn record. The host's
    /// notices about it (at its shell, a refused retire) follow the role, not the spawn's lead.
    #[tokio::test]
    async fn a_sub_agents_notices_go_to_its_lead_after_a_handoff() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "idle", "claude", ("", false)).await;
        let sub = "agent:h/s/c-sub";
        let req: crate::event::SpawnRequested = serde_json::from_value(json!({
            "name": "c-sub", "agent": sub, "host": "h", "session": "s", "repo": "o/r",
            "branch": "c-sub", "profile": "p", "brief": "x", "why": "t",
            "lead": "agent:h/s/old", "level": "implementer"
        }))
        .unwrap();
        let by = |id: &str, kind| Actor {
            kind,
            id: id.into(),
        };
        let spawned = Envelope::new(
            by("agent:h/s/old", ActorKind::Agent),
            "p",
            Known::SpawnRequested(Box::new(req)),
        )
        .into_event();
        let repointed = Envelope::new(
            by("host:h", ActorKind::Host),
            "p",
            Known::AgentRole(crate::event::AgentRole {
                agent: sub.into(),
                level: Some(Level::Implementer),
                lead: Some("agent:h/s/new".into()),
                domain: None,
            }),
        )
        .into_event();
        for e in [&spawned, &repointed] {
            host.replica.lock().unwrap().append(e).unwrap();
        }
        assert_eq!(host.at_shell_leads(sub), ["agent:h/s/new"]);
        host.tell_lead(sub, "o/r", None, "refused").await;
        let to: Vec<String> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.body {
                Body::Known(Known::MsgSent(m)) if m.text == "refused" => Some(m.to),
                _ => None,
            })
            .collect();
        assert_eq!(to, ["agent:h/s/new"]);
    }

    /// `c` ran in `w:5` with the session of `RESTORED`, then herdr went away with it.
    async fn known_and_down(host: &Arc<Host>, name: &str) {
        let mut info: Value = serde_json::from_str(RESTORED).unwrap();
        info["name"] = json!(name);
        host.agent_up("w:5", &info).await;
        host.agent_down("w:5", "gone from herdr").await;
    }

    /// #535: a shell report that could not be written is owed, though nothing says "was up" then.
    #[tokio::test]
    async fn an_unwritten_shell_report_is_told_by_the_next_inventory_once() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let shell: Value = serde_json::from_str(RESTORED_AT_SHELL).unwrap();
        known_and_down(&host, "w").await;
        break_writes(dir.path(), true);
        host.at_shell("w:7", &shell, &HashSet::from(["agent:h/s/w".into()]))
            .await;
        assert!(told(&host).is_empty());
        break_writes(dir.path(), false);
        host.at_shell("w:7", &shell, &HashSet::new()).await;
        host.at_shell("w:7", &shell, &HashSet::new()).await;
        assert_eq!(told(&host).len(), 1);
    }

    /// #404: herdr restores a claude in its pane with its session but without its name. The pane
    /// is that agent again: renamed in herdr, up under its name, and its role holds.
    #[tokio::test]
    async fn a_restored_pane_running_a_known_session_is_re_adopted_and_keeps_its_role() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "working").await;
        let c = "agent:h/s/c";
        host.replica
            .lock()
            .unwrap()
            .append(&role_of(c, Level::RootCoordinator, None))
            .unwrap();
        known_and_down(&host, "c").await;
        assert_eq!(host.view().unwrap().state.coordinator(), None);
        host.agent_up("w:7", &serde_json::from_str(RESTORED).unwrap())
            .await;
        assert_eq!(host.panes.lock().unwrap()["w:7"].agent(), c);
        assert!(
            fake.renames
                .lock()
                .unwrap()
                .contains(&("w:7".into(), "c".into()))
        );
        let rules: Vec<_> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.body {
                Body::Known(Known::AgentRenamed(r)) => Some((r.agent, r.from, r.rule)),
                _ => None,
            })
            .collect();
        assert_eq!(
            rules,
            [(c.into(), Some("agent:h/s/w:7".into()), "session".into())]
        );
        assert_eq!(host.view().unwrap().state.coordinator(), Some(c));
    }

    #[tokio::test]
    async fn a_session_is_remembered_across_a_host_restart_and_never_matches_a_live_agent() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let mut info: Value = serde_json::from_str(RESTORED).unwrap();
        info["name"] = json!("c");
        host.agent_up("w:5", &info).await;
        // `c` is still up in w:5: a second pane on its session is not `c`
        host.agent_up("w:7", &serde_json::from_str(RESTORED).unwrap())
            .await;
        assert_eq!(host.panes.lock().unwrap()["w:7"].agent(), "agent:h/s/w:7");
        // what the next host start reads
        let s = load_sessions(dir.path());
        assert_eq!(
            s.get("agent:h/s/c").map(|s| s.id.as_str()),
            Some("00000000-0000-4000-8000-000000000404")
        );
    }

    /// `name` up in `pane` with the session of `RESTORED`.
    async fn known_up(host: &Arc<Host>, name: &str, pane: &str) {
        let mut info: Value = serde_json::from_str(RESTORED).unwrap();
        info["name"] = json!(name);
        host.agent_up(pane, &info).await;
    }

    /// herdr restarted under a running host: `c` was up in `w:5`, its pane came back as `w:7` at
    /// its shell. Its lead hears once, with the command that resumes it; nothing is started and
    /// the bare shell is no agent.
    #[tokio::test]
    async fn a_known_agent_back_at_its_shell_is_reported_once_to_its_lead() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "working").await;
        host.replica
            .lock()
            .unwrap()
            .append(&role_of(
                "agent:h/s/c",
                Level::Implementer,
                Some("agent:h/s/lead"),
            ))
            .unwrap();
        known_up(&host, "c", "w:5").await;
        let before = host.key_of("agent:h/s/c");
        *fake.list.lock().unwrap() =
            vec![a_listed(), serde_json::from_str(RESTORED_AT_SHELL).unwrap()];
        host.inventory().await.unwrap();
        host.inventory().await.unwrap();
        let got = told(&host);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, "agent:h/s/lead");
        assert!(
            got[0].1.contains(
                "herdr pane run w:7 'claude --resume 00000000-0000-4000-8000-000000000404'"
            ),
            "{}",
            got[0].1
        );
        assert!(
            !host.key_of("agent:h/s/c").same(&before),
            "an attempt at the old program is over"
        );
        // The program ended, so the fold starts its tells' rings over.
        let log = std::fs::read_to_string(dir.path().join("spool.jsonl")).unwrap();
        assert!(log.contains("\"agent.cleared\""), "{log}");
        // the fake panics on any other call, a `pane.run` included
        assert!(
            !fake
                .prompts
                .lock()
                .unwrap()
                .iter()
                .any(|p| p.contains("--resume")),
            "nothing is started"
        );
        let panes = host.panes.lock().unwrap();
        assert!(!panes.contains_key("w:5"));
        assert!(
            matches!(panes.get("w:7"), Some(Pane::AtShell { reported: true, .. })),
            "the shell stays known after its report: {:?}",
            panes.keys().collect::<Vec<_>>()
        );
    }

    /// An agent the hub already had down (it left its pane on purpose) is not reported.
    #[tokio::test]
    async fn an_agent_already_down_is_not_reported_at_its_shell() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "working").await;
        known_and_down(&host, "c").await;
        *fake.list.lock().unwrap() =
            vec![a_listed(), serde_json::from_str(RESTORED_AT_SHELL).unwrap()];
        host.inventory().await.unwrap();
        assert!(told(&host).is_empty(), "{:?}", told(&host));
    }

    /// The coordinator back at its shell (#402's reply: named, no agent, no session) is told to
    /// every domain lead that is up, and does not hold the role from a bare shell.
    #[tokio::test]
    async fn the_coordinator_back_at_its_shell_is_reported_to_every_up_domain_lead() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "working").await;
        for e in [
            role_of("agent:h/s/coordinator", Level::RootCoordinator, None),
            role_of("agent:h/s/a", Level::DomainLead, None),
            role_of("agent:h/s/gone", Level::DomainLead, None),
        ] {
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        known_up(&host, "coordinator", "w51:p1").await;
        let got: Value = serde_json::from_str(AT_SHELL_402).unwrap();
        *fake.list.lock().unwrap() = vec![a_listed(), got["agent"].clone()];
        host.inventory().await.unwrap();
        let got = told(&host);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, "agent:h/s/a");
        assert!(
            got[0].1.contains("herdr pane run w51:p1 'claude --resume "),
            "{}",
            got[0].1
        );
        assert_eq!(host.view().unwrap().state.coordinator(), None);
    }

    /// The #404 case end to end: a new host process on the same data dir re-adopts the pane.
    #[tokio::test]
    async fn a_new_host_on_the_same_data_dir_re_adopts_the_restored_pane() {
        let dir = tempfile::tempdir().unwrap();
        {
            let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
            known_and_down(&host, "c").await;
        }
        std::fs::remove_file(dir.path().join("herdr.sock")).unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "working").await;
        host.agent_up("w:7", &serde_json::from_str(RESTORED).unwrap())
            .await;
        assert_eq!(host.panes.lock().unwrap()["w:7"].agent(), "agent:h/s/c");
        assert!(
            fake.renames
                .lock()
                .unwrap()
                .contains(&("w:7".into(), "c".into()))
        );
    }

    /// #760: `c` is up in `w:5` with a task, a role and a spawn record; herdr alone renames the
    /// pane `herdr-name` and the host restarts, its pane listed with `session`.
    async fn herdr_renamed_then_restarted(
        dir: &Path,
        session: &str,
    ) -> (Arc<Host>, Arc<FakeHerdr>) {
        let c = "agent:h/s/c";
        {
            // No delivery loop: the loop outlives this host, shares the data folder and the
            // socket path with the next one, and its ring would hold that one's typing lock
            // (#2938).
            let (host, _fake, _) = fake_host(dir, "working", "claude", ("> ", true)).await;
            let req: SpawnRequested = serde_json::from_value(json!({
                "name": "c", "agent": c, "host": "h", "session": "s", "repo": "owner/repo",
                "branch": "b", "profile": "p", "brief": "x", "why": "t", "lead": "agent:h/s/lead"
            }))
            .unwrap();
            let lead = Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/lead".into(),
            };
            let ev = |body| Envelope::new(lead.clone(), "p", body);
            let task = |body| ev(body).task("task:p/t");
            for e in [
                ev(Known::SpawnRequested(Box::new(req))).into_event(),
                role_of(c, Level::Implementer, Some("agent:h/s/lead")),
                task(Known::TaskCreated(TaskCreated {
                    title: "t".into(),
                    url: None,
                }))
                .into_event(),
                task(Known::TaskAssigned(TaskAssigned {
                    expect: None,
                    agent: c.into(),
                    lead: None,
                }))
                .into_event(),
            ] {
                host.replica.lock().unwrap().append(&e).unwrap();
            }
            known_up(&host, "c", "w:5").await;
        }
        std::fs::remove_file(dir.join("herdr.sock")).unwrap();
        let (host, fake, _) = host_on_fake(dir, "working").await;
        let mut listed: Value = serde_json::from_str(RESTORED).unwrap();
        listed["name"] = json!("herdr-name");
        listed["pane_id"] = json!("w:5");
        listed["agent_session"]["value"] = json!(session);
        *fake.list.lock().unwrap() = vec![a_listed(), listed];
        host.inventory().await.unwrap();
        (host, fake)
    }

    /// #760: a rename in herdr alone does not split the agent at the host's next start.
    #[tokio::test]
    async fn a_herdr_only_rename_keeps_the_agent_across_a_host_restart() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake) =
            herdr_renamed_then_restarted(dir.path(), "00000000-0000-4000-8000-000000000404").await;
        let c = "agent:h/s/c";
        assert_eq!(host.panes.lock().unwrap()["w:5"].agent(), c);
        let view = host.view().unwrap();
        let s = &view.state;
        assert!(s.agents.get(c).is_some(), "still up");
        assert!(
            s.agents.get("agent:h/s/herdr-name").is_none(),
            "no second agent"
        );
        assert_eq!(s.tasks["task:p/t"].owner(), Some(c));
        assert_eq!(s.roles[c].lead.as_deref(), Some("agent:h/s/lead"));
        assert!(s.spawns.values().any(|sp| sp.request.agent == c));
        assert!(!types(&host).contains(&"agent.down".to_string()));
    }

    /// #760: herdr calls the held agent's pane by another name, so its screen is read and the
    /// nudger types into its pane, never into the fleet's name herdr may give another pane.
    #[tokio::test]
    async fn a_held_agent_is_read_and_nudged_in_its_pane() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) =
            herdr_renamed_then_restarted(dir.path(), "00000000-0000-4000-8000-000000000404").await;
        let c = "agent:h/s/c";
        *fake.echo.lock().unwrap() = false;
        *fake.screen.lock().unwrap() = "> queued text\nUNSENT".into();
        fake.reads.lock().unwrap().clear();
        let state = host.view().unwrap().state.clone();
        assert!(crate::stuck::screen(&host, &state, c).await.is_some());
        let cfg = crate::fleet_config::NudgeCfg {
            kinds: vec!["claude".into()],
            unsent_hints: vec!["UNSENT".into()],
        };
        let mut seen = crate::chores::Seen::default();
        // The first sighting counts; the second sends Enter.
        for _ in 0..2 {
            crate::chores::nudge(&host, &state, "owner/repo", &cfg, &mut seen, Utc::now()).await;
        }
        let reads = fake.reads.lock().unwrap().clone();
        assert!(
            reads.iter().filter(|t| *t != "w:1").all(|t| t == "w:5"),
            "{reads:?}"
        );
        assert!(reads.contains(&"w:5".to_string()), "{reads:?}");
        assert_eq!(
            *fake.keys.lock().unwrap(),
            [("w:5".into(), json!(["enter"]))]
        );
    }

    /// #2459: over a question with the cursor on `Submit` the nudge presses nothing, though the
    /// screen holds what it would press Enter for.
    #[tokio::test]
    async fn a_question_on_submit_is_not_nudged() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) =
            herdr_renamed_then_restarted(dir.path(), "00000000-0000-4000-8000-000000000404").await;
        *fake.echo.lock().unwrap() = false;
        *fake.screen.lock().unwrap() =
            "> queued text\nUNSENT\n  ❯    Submit\n\n  ↑/↓ to navigate · enter to confirm · esc to cancel"
                .into();
        let state = host.view().unwrap().state.clone();
        let cfg = crate::fleet_config::NudgeCfg {
            kinds: vec!["claude".into()],
            unsent_hints: vec!["UNSENT".into()],
        };
        let mut seen = crate::chores::Seen::default();
        for _ in 0..3 {
            crate::chores::nudge(&host, &state, "owner/repo", &cfg, &mut seen, Utc::now()).await;
        }
        assert!(fake.keys.lock().unwrap().is_empty());
    }

    /// #2714: the nudge types under the same lock as a ring, over a box that holds what it
    /// expects; a step held back is no try, and uses no cooldown.
    #[tokio::test]
    async fn a_nudge_waits_for_the_typing_lock_and_leaves_other_text_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) =
            herdr_renamed_then_restarted(dir.path(), "00000000-0000-4000-8000-000000000404").await;
        *fake.echo.lock().unwrap() = false;
        *fake.screen.lock().unwrap() = "> queued text\nUNSENT".into();
        let state = host.view().unwrap().state.clone();
        let cfg = crate::fleet_config::NudgeCfg {
            kinds: vec!["claude".into()],
            unsent_hints: vec!["UNSENT".into()],
        };
        let mut seen = crate::chores::Seen::default();
        let t0 = Utc::now();
        let at = |s| t0 + chrono::Duration::seconds(s);
        crate::chores::nudge(&host, &state, "owner/repo", &cfg, &mut seen, at(0)).await;

        let ring = host.typing_lock().await;
        {
            let pass = crate::chores::nudge(&host, &state, "owner/repo", &cfg, &mut seen, at(60));
            tokio::pin!(pass);
            let waited = tokio::time::timeout(std::time::Duration::from_millis(500), &mut pass);
            assert!(waited.await.is_err(), "it typed while a ring held the lock");
            assert!(fake.keys.lock().unwrap().is_empty());
            drop(ring);
            pass.await;
        }
        let enter = ("w:5".to_string(), json!(["enter"]));
        assert_eq!(*fake.keys.lock().unwrap(), std::slice::from_ref(&enter));

        // Someone's half-written line, styled as a box holds it.
        let rule = "─".repeat(20);
        *fake.screen.lock().unwrap() = format!("\u{1b}[0m{rule}\n❯ half a thought\n{rule}\nUNSENT");
        crate::chores::nudge(&host, &state, "owner/repo", &cfg, &mut seen, at(120)).await;
        assert_eq!(fake.keys.lock().unwrap().len(), 1);

        // Gone a second later: the Enter goes, the held step having used no cooldown.
        *fake.screen.lock().unwrap() = "> queued text\nUNSENT".into();
        crate::chores::nudge(&host, &state, "owner/repo", &cfg, &mut seen, at(121)).await;
        assert_eq!(*fake.keys.lock().unwrap(), [enter.clone(), enter]);
    }

    /// #2714: a hung program may show no box, so an unreadable one does not stop its Escape;
    /// text seen in the box does, and the hang is then still due.
    #[tokio::test]
    async fn a_hung_program_is_interrupted_unless_text_is_seen_in_its_box() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) =
            herdr_renamed_then_restarted(dir.path(), "00000000-0000-4000-8000-000000000404").await;
        *fake.echo.lock().unwrap() = false;
        let rule = "─".repeat(20);
        *fake.screen.lock().unwrap() =
            format!("\u{1b}[0m⠋ Thinking (esc to interrupt)\n{rule}\n❯ half\n{rule}");
        let state = host.view().unwrap().state.clone();
        let cfg = crate::fleet_config::NudgeCfg {
            kinds: vec!["claude".into()],
            unsent_hints: Vec::new(),
        };
        let mut seen = crate::chores::Seen::default();
        let t0 = Utc::now();
        let at = |m| t0 + chrono::Duration::minutes(m);
        for m in [0, 16] {
            crate::chores::nudge(&host, &state, "owner/repo", &cfg, &mut seen, at(m)).await;
        }
        assert!(fake.keys.lock().unwrap().is_empty());

        // The styled read fails from here on, the plain one still shows the same screen.
        *fake.unstyled.lock().unwrap() = true;
        crate::chores::nudge(&host, &state, "owner/repo", &cfg, &mut seen, at(17)).await;
        let escape = ("w:5".to_string(), json!(["escape"]));
        assert_eq!(*fake.keys.lock().unwrap(), [escape.clone(), escape]);
        assert!(
            typed_into_it(&fake).is_empty(),
            "no line over an unread box"
        );
    }

    /// What was typed into the nudged agent's pane, by anybody: the host's rings of the
    /// fixture's tell go to another agent's.
    fn typed_into_it(fake: &FakeHerdr) -> Vec<String> {
        let prompted = fake.prompted.lock().unwrap();
        let mine = prompted.iter().filter(|(to, _)| to == "w:5");
        mine.map(|(_, text)| text.clone()).collect()
    }

    /// #2714: a typing given up on may still land, so it is not typed again.
    #[tokio::test]
    async fn a_nudge_whose_typing_times_out_is_not_typed_again() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) =
            herdr_renamed_then_restarted(dir.path(), "00000000-0000-4000-8000-000000000404").await;
        *fake.echo.lock().unwrap() = false;
        *fake.screen.lock().unwrap() = "Something went wrong\n".into();
        *fake.prompt_delay.lock().unwrap() = 3_000;
        let mut state = host.view().unwrap().state.clone();
        state.agents.get_mut("agent:h/s/c").unwrap().state = crate::event::AgentState::Idle;
        let cfg = crate::fleet_config::NudgeCfg {
            kinds: vec!["claude".into()],
            unsent_hints: Vec::new(),
        };
        let mut seen = crate::chores::Seen::default();
        let t0 = Utc::now();
        for s in [0, 60] {
            let now = t0 + chrono::Duration::seconds(s);
            crate::chores::nudge(&host, &state, "owner/repo", &cfg, &mut seen, now).await;
        }
        assert_eq!(
            typed_into_it(&fake).len(),
            1,
            "{:?}",
            fake.prompted.lock().unwrap()
        );
    }

    /// #2938: a nudge that finds another process typing types nothing, is no try, and goes at
    /// the next pass, once.
    #[tokio::test]
    async fn a_nudge_that_finds_the_typing_lock_taken_goes_at_the_next_pass_once() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) =
            herdr_renamed_then_restarted(dir.path(), "00000000-0000-4000-8000-000000000404").await;
        *fake.echo.lock().unwrap() = false;
        *fake.screen.lock().unwrap() = "Something went wrong\n".into();
        let mut state = host.view().unwrap().state.clone();
        state.agents.get_mut("agent:h/s/c").unwrap().state = crate::event::AgentState::Idle;
        let cfg = crate::fleet_config::NudgeCfg {
            kinds: vec!["claude".into()],
            unsent_hints: Vec::new(),
        };
        let mut seen = crate::chores::Seen::default();
        let t0 = Utc::now();
        let lock = host.cfg.data_dir.join(crate::lock::TYPING);
        // The host's own ring may hold it for a moment.
        let mut held = None;
        for _ in 0..1000 {
            held = crate::lock::try_lock(&lock).unwrap();
            if held.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(held.is_some(), "the lock was never free");
        crate::chores::nudge(&host, &state, "owner/repo", &cfg, &mut seen, t0).await;
        assert_eq!(typed_into_it(&fake), Vec::<String>::new());
        drop(held);
        for s in [60, 61] {
            let now = t0 + chrono::Duration::seconds(s);
            crate::chores::nudge(&host, &state, "owner/repo", &cfg, &mut seen, now).await;
        }
        assert_eq!(typed_into_it(&fake).len(), 1);
    }

    /// #2714: a program with no box reader gets its Enter as before, and one whose reader
    /// takes a placeholder for text still gets its Escape when hung.
    #[tokio::test]
    async fn what_a_box_reader_cannot_say_does_not_hold_a_nudge() {
        let rule = "─".repeat(20);
        let unsent = format!("{rule}\n❭ fix it\n{rule}\nSWE · Context: 1%\n");
        let hung = format!("\u{1b}[0m⠋ (esc to cancel)\n{rule}\n> Ask anything\n{rule}");
        for (kind, screen, later, key) in
            [("cursor", unsent, 1, "enter"), ("agy", hung, 16, "escape")]
        {
            let dir = tempfile::tempdir().unwrap();
            let session = "00000000-0000-4000-8000-000000000404";
            let (host, fake) = herdr_renamed_then_restarted(dir.path(), session).await;
            *fake.echo.lock().unwrap() = false;
            *fake.screen.lock().unwrap() = screen;
            let mut state = host.view().unwrap().state.clone();
            state.agents.get_mut("agent:h/s/c").unwrap().kind = Some(kind.into());
            let cfg = crate::fleet_config::NudgeCfg {
                kinds: vec![kind.into()],
                unsent_hints: Vec::new(),
            };
            let mut seen = crate::chores::Seen::default();
            let t0 = Utc::now();
            for m in [0, later] {
                let now = t0 + chrono::Duration::minutes(m);
                crate::chores::nudge(&host, &state, "owner/repo", &cfg, &mut seen, now).await;
            }
            let keys = fake.keys.lock().unwrap();
            assert_eq!(keys.first(), Some(&("w:5".into(), json!([key]))), "{kind}");
        }
    }

    /// #2714: a resend held back after its Escape goes once the box is free, and at the bound
    /// the lead hears of it, without the words.
    #[tokio::test]
    async fn a_resend_held_back_after_an_escape_is_sent_later_or_said_lost() {
        let rule = "─".repeat(20);
        let held = format!("{rule}\n❭ fix the bug\n{rule}\nSWE · Context: 1%\u{1b}[0m\n");
        let free =
            format!("{rule}\n❭ Guide Devin while it works\n{rule}\nSWE · Context: 1%\u{1b}[0m\n");
        for freed in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let session = "00000000-0000-4000-8000-000000000404";
            let (host, fake) = herdr_renamed_then_restarted(dir.path(), session).await;
            *fake.echo.lock().unwrap() = false;
            *fake.screen.lock().unwrap() = held.clone();
            let mut state = host.view().unwrap().state.clone();
            state.agents.get_mut("agent:h/s/c").unwrap().kind = Some("devin".into());
            let cfg = crate::fleet_config::NudgeCfg {
                kinds: vec!["devin".into()],
                unsent_hints: Vec::new(),
            };
            let mut seen = crate::chores::Seen::default();
            let t0 = Utc::now();
            let at = |pass| t0 + chrono::Duration::minutes(pass);
            // Seen, Enter, Enter, then the Escape, its resend held over the same text.
            for pass in 0..4 {
                crate::chores::nudge(&host, &state, "owner/repo", &cfg, &mut seen, at(pass)).await;
            }
            assert!(
                typed_into_it(&fake).is_empty(),
                "{:?}",
                typed_into_it(&fake)
            );
            assert_eq!(fake.keys.lock().unwrap().len(), 3);
            if freed {
                *fake.screen.lock().unwrap() = free.clone();
            }
            for pass in 4..10 {
                crate::chores::nudge(&host, &state, "owner/repo", &cfg, &mut seen, at(pass)).await;
            }
            let lost: Vec<String> = host
                .replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .into_iter()
                .filter_map(|e| match e.body {
                    Body::Known(Known::MsgSent(m))
                        if m.text.contains("could not be sent again") =>
                    {
                        Some(m.text)
                    }
                    _ => None,
                })
                .collect();
            if freed {
                assert_eq!(typed_into_it(&fake), ["fix the bug"]);
                assert!(lost.is_empty(), "{lost:?}");
            } else {
                assert!(
                    typed_into_it(&fake).is_empty(),
                    "{:?}",
                    typed_into_it(&fake)
                );
                assert_eq!(lost.len(), 1, "{lost:?}");
                assert!(!lost[0].contains("fix the bug"), "{lost:?}");
            }
        }
    }

    /// #760: a pane that closed and opened a new agent in the same pane id is a new agent.
    #[tokio::test]
    async fn a_new_session_in_the_pane_under_another_name_is_a_new_agent() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake) =
            herdr_renamed_then_restarted(dir.path(), "00000000-0000-4000-8000-000000000760").await;
        assert_eq!(
            host.panes.lock().unwrap()["w:5"].agent(),
            "agent:h/s/herdr-name"
        );
        let view = host.view().unwrap();
        assert!(view.state.agents.get("agent:h/s/c").is_none(), "c is down");
        assert!(view.state.agents.get("agent:h/s/herdr-name").is_some());
    }

    /// With no domain lead up yet, the coordinator's report stays owed; a later inventory with
    /// one up makes it, once.
    #[tokio::test]
    async fn the_coordinators_report_waits_for_a_domain_lead_to_be_up() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "working").await;
        for e in [
            role_of("agent:h/s/coordinator", Level::RootCoordinator, None),
            role_of("agent:h/s/dl", Level::DomainLead, None),
        ] {
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        known_up(&host, "coordinator", "w:5").await;
        let shell: Value = serde_json::from_str(RESTORED_AT_SHELL).unwrap();
        *fake.list.lock().unwrap() = vec![shell.clone()];
        host.inventory().await.unwrap();
        assert!(told(&host).is_empty(), "no domain lead is up");
        let lead =
            json!({ "name": "dl", "agent": "claude", "agent_status": "idle", "pane_id": "w:8" });
        *fake.list.lock().unwrap() = vec![shell, lead];
        host.inventory().await.unwrap();
        host.inventory().await.unwrap();
        let got = told(&host);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, "agent:h/s/dl");
    }

    /// A spawned worker at its shell is reported to its spawn's lead; an agent with no spawn
    /// and no role to the coordinator.
    #[tokio::test]
    async fn a_spawned_worker_at_its_shell_is_reported_to_its_spawns_lead() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let req: SpawnRequested = serde_json::from_value(json!({
            "name": "w", "agent": "agent:h/s/w", "host": "h", "session": "s", "repo": "owner/repo",
            "branch": "b", "profile": "p", "brief": "x", "why": "t", "lead": "agent:h/s/lead"
        }))
        .unwrap();
        let ask = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/coord".into(),
            },
            "p",
            Known::SpawnRequested(Box::new(req)),
        );
        host.replica
            .lock()
            .unwrap()
            .append(&ask.into_event())
            .unwrap();
        let shell: Value = serde_json::from_str(RESTORED_AT_SHELL).unwrap();
        known_and_down(&host, "w").await;
        host.at_shell("w:7", &shell, &HashSet::from(["agent:h/s/w".into()]))
            .await;
        assert_eq!(told(&host)[0].0, "agent:h/s/lead");
        known_and_down(&host, "x").await; // the same session, now x's
        host.at_shell("w:9", &shell, &HashSet::from(["agent:h/s/x".into()]))
            .await;
        assert_eq!(told(&host)[1].0, COORDINATOR);
    }

    /// #535: an inventory's `agent.list` is a snapshot of when herdr was asked. An adoption
    /// that lands while that answer is in flight is newer than the snapshot: reconciliation
    /// must not remove it or publish its down.
    #[tokio::test]
    async fn a_stale_inventory_does_not_take_down_a_just_adopted_agent() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "working").await;
        *fake.list.lock().unwrap() = Vec::new();
        *fake.list_delay.lock().unwrap() = 150;
        let h = host.clone();
        let inventory = tokio::spawn(async move { h.inventory().await });
        for _ in 0..100 {
            if *fake.list_calls.lock().unwrap() > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            *fake.list_calls.lock().unwrap(),
            1,
            "the inventory did not ask herdr"
        );
        let adopted = json!({ "name": "b", "agent": "claude", "agent_status": "idle" });
        host.adopted("w:1", &adopted).await;
        inventory.await.unwrap().unwrap();
        let agent = host
            .panes
            .lock()
            .unwrap()
            .get("w:1")
            .map(|l| l.agent().to_string());
        assert_eq!(agent.as_deref(), Some("agent:h/s/b"));
        let downs_b = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.body {
                Body::Known(Known::AgentDown(d)) if d.agent == "agent:h/s/b" => Some(d.reason),
                _ => None,
            })
            .count();
        assert_eq!(downs_b, 0, "the stale list downed the adoption");
    }

    /// #535: two panes under one name. Closing the one the hub holds the agent in passes its
    /// session to the other, so the other's close still ends the agent.
    #[tokio::test]
    async fn a_same_name_pane_takes_over_the_session_and_can_end_the_agent() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "idle" });
        host.agent_up("w:2", &info).await;
        let up = |host: &Host| {
            let view = host.view().unwrap();
            view.state.agents.contains_key("agent:h/s/a")
        };
        host.agent_down("w:2", "pane closed").await;
        assert!(up(&host), "w:1 still runs it");
        host.agent_down("w:1", "pane closed").await;
        assert!(!up(&host), "the last pane's close ends it");
    }

    /// #535: a pane that closes while `agent.list` is in flight stays closed.
    #[tokio::test]
    async fn a_stale_inventory_does_not_bring_back_a_closed_pane() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "working").await;
        let row =
            json!({ "name": "a", "agent": "claude", "agent_status": "idle", "pane_id": "w:1" });
        *fake.list.lock().unwrap() = vec![row];
        *fake.list_delay.lock().unwrap() = 150;
        let h = host.clone();
        let inventory = tokio::spawn(async move { h.inventory().await });
        for _ in 0..100 {
            if *fake.list_calls.lock().unwrap() > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        host.agent_down("w:1", "pane closed").await;
        inventory.await.unwrap().unwrap();
        assert!(!host.panes.lock().unwrap().contains_key("w:1"));
        let view = host.view().unwrap();
        assert!(!view.state.agents.contains_key("agent:h/s/a"));
    }

    /// #535: closing the pane that does not hold the session must not push its stale one on
    /// the pane that does.
    #[tokio::test]
    async fn closing_the_older_same_name_pane_leaves_the_newer_session_able_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "idle" });
        host.agent_up("w:2", &info).await;
        host.agent_down("w:1", "pane closed").await;
        host.agent_down("w:2", "pane closed").await;
        let view = host.view().unwrap();
        assert!(!view.state.agents.contains_key("agent:h/s/a"));
    }

    #[tokio::test]
    async fn an_adopted_pane_is_up_under_its_new_name_and_the_old_record_goes_down() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let info = json!({ "name": "b", "agent": "claude", "agent_status": "idle" });
        let session = up_session(&host).unwrap();
        host.adopted("w:1", &info).await;
        assert_eq!(host.panes.lock().unwrap()["w:1"].agent(), "agent:h/s/b");
        let downs: Vec<_> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.body {
                Body::Known(Known::AgentDown(d)) => Some((d.agent, d.reason, d.session)),
                _ => None,
            })
            .collect();
        // #574: the down names the session it ends.
        assert_eq!(
            downs,
            [(
                "agent:h/s/a".to_string(),
                Some("adopted as b".to_string()),
                Some(session)
            )]
        );
    }

    /// #574: the down of an agent herdr no longer lists names the session the hub has it in.
    #[tokio::test]
    async fn the_down_of_an_unlisted_agent_names_its_session() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "working").await;
        let session = up_session(&host).unwrap();
        *fake.list.lock().unwrap() = Vec::new();
        host.inventory().await.unwrap();
        let downs: Vec<_> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.body {
                Body::Known(Known::AgentDown(d)) => Some((d.reason, d.session)),
                _ => None,
            })
            .collect();
        assert_eq!(
            downs,
            [(Some("gone from herdr".to_string()), Some(session))]
        );
    }

    #[tokio::test]
    async fn adopting_a_pane_with_no_agent_in_it_registers_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        host.adopted("w:9", &json!({ "name": "b", "agent_status": "idle" }))
            .await;
        assert!(!host.panes.lock().unwrap().contains_key("w:9"));
    }

    #[tokio::test]
    async fn a_closed_pane_takes_its_agents_scratch_dir_and_a_left_one_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let scratch = crate::tmpdir::dir("agent:h/s/a").unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("x"), "x").unwrap();
        host.agent_down("w:1", "agent left the pane").await;
        assert!(scratch.exists(), "a live shell may still use it");
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "idle" });
        host.agent_up("w:1", &info).await;
        host.agent_down("w:1", "pane closed").await;
        assert!(!scratch.exists());
        // #1444: a retire holds it until it removes its tree.
        std::fs::create_dir_all(&scratch).unwrap();
        crate::tmpdir::hold("agent:h/s/a", dir.path().to_str().unwrap()).unwrap();
        host.agent_up("w:1", &info).await;
        host.agent_down("w:1", "pane closed").await;
        assert!(scratch.exists(), "a retire that has not removed its tree");
        crate::tmpdir::remove(&scratch).unwrap();
    }
}

/// #2215: what herdr's own word decides of a close.
#[cfg(test)]
mod close_proof_tests {
    use crate::host::tests::*;
    use serde_json::json;

    async fn note(host: &crate::host::Host) {
        let server = host.cfg.mux.server().await.ok();
        host.note_server("w:1", server).await;
    }

    #[tokio::test]
    async fn only_a_pane_its_server_no_longer_has_takes_the_scratch_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let scratch = crate::tmpdir::dir("agent:h/s/a").unwrap();
        let up = || {
            host.view()
                .unwrap()
                .state
                .agents
                .contains_key("agent:h/s/a")
        };
        let again = || async {
            host.agent_up("w:1", &json!({ "name": "a", "agent": "claude" }))
                .await;
            std::fs::create_dir_all(&scratch).unwrap();
        };

        // herdr still has the pane: whatever told of a close, it is none.
        again().await;
        note(&host).await;
        host.pane_close("w:1", "pane closed").await;
        assert!(!up() && scratch.exists());

        // No server was heard to list it: nothing says this one ever had it.
        again().await;
        host.pane_servers.lock().unwrap().clear();
        fake.closed_panes.lock().unwrap().insert("w:1".into());
        host.pane_close("w:1", "pane closed").await;
        assert!(!up() && scratch.exists());

        // The same server, and it has the pane no more.
        fake.closed_panes.lock().unwrap().clear();
        again().await;
        note(&host).await;
        fake.closed_panes.lock().unwrap().insert("w:1".into());
        host.pane_close("w:1", "pane closed").await;
        assert!(!up() && !scratch.exists());
    }
}

/// #2215: a lost multiplexer is not a closed pane, on a live tmux server of the test's own.
#[cfg(test)]
mod lost_server_tests {
    use super::*;

    struct LiveTmux {
        host: Arc<Host>,
        socket: String,
        dir: tempfile::TempDir,
        /// Ends the server, however the test ends.
        _watch: crate::test_watch::Watch,
    }

    impl LiveTmux {
        fn tmux(&self, args: &[&str]) -> String {
            let out = std::process::Command::new("tmux")
                .args(["-L", &self.socket, "-f", "/dev/null"])
                .args(args)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }

        /// What each pane runs: a program named `claude`, which `start` links.
        fn program(dir: &std::path::Path) -> String {
            format!("{} -c 'sleep 600 & wait'", dir.join("claude").display())
        }

        /// A host on a fresh server, with one pane per name running a program named `claude`.
        async fn start(tag: &str, names: &[&str]) -> Option<(LiveTmux, Vec<String>)> {
            if std::process::Command::new("tmux")
                .arg("-V")
                .output()
                .is_err()
            {
                assert!(std::env::var_os("AGENT_FLEET_REQUIRE_TMUX").is_none());
                eprintln!("tmux unavailable: skipped");
                return None;
            }
            let dir = tempfile::tempdir().unwrap();
            let inst = format!("lost-{tag}-{}", std::process::id());
            let mux =
                crate::mux::Mux::Tmux(Arc::new(crate::mux::Tmux::new(&inst, "fleet").unwrap()));
            let cfg = Config {
                host: "h".into(),
                session: "s".into(),
                mux,
                replica: dir.path().join("replica.db"),
                data_dir: dir.path().to_path_buf(),
                repos: Vec::new(),
                checkouts: Default::default(),
                config_dir: None,
                locks: Vec::new(),
                heavy_root: None,
                lower: false,
                stall_min: 15,
                waiting_min: 10,
                stuck_act: false,
                scratch: None,
            };
            let client = Client::new(
                "http://127.0.0.1:1",
                "t".into(),
                dir.path().join("spool.jsonl"),
            );
            let store = Store::open(&dir.path().join("replica.db")).unwrap();
            let host = Arc::new(Host::new(cfg, client, store));
            // As in production, the close event comes long before the next re-read.
            *host.slow_reread.lock().unwrap() = Some(Duration::from_secs(600));
            let socket = format!("agent-fleet-{inst}");
            let watch = crate::test_watch::Watch::new();
            watch.tmux_named(&socket);
            watch.folder(dir.path());
            let fleet = LiveTmux {
                host,
                socket,
                dir,
                _watch: watch,
            };
            let claude = fleet.dir.path().join("claude");
            // Bash under the agent's name (`sleep` may be one binary for all of coreutils).
            std::os::unix::fs::symlink("/bin/bash", &claude).unwrap();
            let claude = Self::program(fleet.dir.path());
            let mut panes = Vec::new();
            for (i, name) in names.iter().enumerate() {
                let new: &[&str] = if i == 0 {
                    &["new-session", "-d", "-s", "fleet", "-x", "120", "-y", "40"]
                } else {
                    &["new-window", "-d", "-t", "=fleet:"]
                };
                let mut args = new.to_vec();
                args.extend(["-P", "-F", "#{pane_id}", &claude]);
                let pane = fleet.tmux(&args);
                fleet.tmux(&["set-option", "-p", "-t", &pane, "@fleet_name", name]);
                panes.push(pane);
            }
            fleet.tmux(&["set-option", "-s", "exit-empty", "off"]);
            tokio::spawn(fleet.host.clone().presence_loop());
            for name in names {
                fleet.until(|h| up(h, name)).await;
            }
            Some((fleet, panes))
        }

        /// For what must come: a long limit costs nothing when all is well, and on a busy
        /// machine one of these waits has taken over 10 s.
        async fn until(&self, done: impl Fn(&Host) -> bool) {
            for _ in 0..3000 {
                if done(&self.host) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let v = self.host.view().unwrap();
            // What the host holds of each pane (#2369): a close it never heard of still reads
            // as a running agent.
            panic!(
                "not reached in 60 s: agents {:?}; the host's panes: {:?}; tmux's panes: {}",
                v.state.agents.iter().map(|(k, _)| k).collect::<Vec<_>>(),
                *self.host.panes.read(),
                self.tmux(&[
                    "list-panes",
                    "-a",
                    "-F",
                    "#{pane_id} #{pane_current_command} #{pane_dead} #{@fleet_name}"
                ])
            );
        }
    }

    /// Returns when whatever took the agents down has finished, its removals included: the
    /// host holds the panes' one write permit from before it says an agent is down to its end.
    async fn downs_done(host: &Host) {
        drop(host.panes.write().await);
    }

    fn up(host: &Host, name: &str) -> bool {
        let id = format!("agent:h/s/{name}");
        host.view().unwrap().state.agents.contains_key(&id)
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let d = crate::tmpdir::dir(&format!("agent:h/s/{name}")).unwrap();
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("fleet-settings.json"), "{}").unwrap();
        d
    }

    #[tokio::test]
    async fn a_server_that_ends_takes_no_scratch_folder() {
        let Some((fleet, _)) = LiveTmux::start("end", &["a", "b"]).await else {
            return;
        };
        let dirs = [scratch("a"), scratch("b")];
        fleet.tmux(&["kill-server"]);
        fleet.until(|h| !up(h, "a") && !up(h, "b")).await;
        downs_done(&fleet.host).await;
        for d in &dirs {
            assert!(d.exists(), "{} was removed", d.display());
        }
    }

    #[tokio::test]
    async fn a_server_back_with_the_same_pane_ids_takes_no_scratch_folder() {
        let Some((fleet, panes)) = LiveTmux::start("back", &["a"]).await else {
            return;
        };
        let dir = scratch("a");
        fleet.tmux(&["kill-server"]);
        // At once, so that one poll may see the old server's `%0` and then the new one's. The
        // old server may still be on its way out: then there is no pane yet.
        // The new pane runs an agent too. At a shell, the old pane's status watch may take `a`
        // down first, as an agent that left it: that removes nothing by itself, and the test
        // would pass without asking whether the close was proved.
        let claude = LiveTmux::program(fleet.dir.path());
        let start = [
            "new-session",
            "-d",
            "-s",
            "fleet",
            "-P",
            "-F",
            "#{pane_id}",
            &claude,
        ];
        let mut again = fleet.tmux(&start);
        for _ in 0..500 {
            if !again.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            again = fleet.tmux(&start);
        }
        assert_eq!(again, panes[0], "a new server counts from the start again");
        fleet.until(|h| !up(h, "a")).await;
        downs_done(&fleet.host).await;
        assert!(dir.exists(), "{} was removed", dir.display());
    }

    #[tokio::test]
    async fn a_real_close_still_cleans_up_the_last_pane_included() {
        let Some((fleet, panes)) = LiveTmux::start("close", &["a", "b"]).await else {
            return;
        };
        for (name, pane) in ["a", "b"].into_iter().zip(&panes) {
            let d = scratch(name);
            fleet.tmux(&["kill-pane", "-t", pane]);
            fleet.until(|h| !up(h, name)).await;
            fleet.until(|_| !d.exists()).await;
        }
    }
}
