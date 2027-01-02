//! The host's side of a succession (#1356): a handoff's successor takes the name of the agent it
//! replaced. First the old session's herdr pane takes the `-prev` name, so nothing it runs is
//! read as the name's; then `agent.renamed` of rule `succeed` moves the records at the hub; then
//! `Host::renamed` moves this host's own records and the successor's pane. The state it works
//! from is the hub's (`NameMove::Due`), so a host that died in between goes on with its next
//! tick.

use anyhow::Context;

use super::*;
use crate::handoff::{Handoff, NameMove};
use crate::program::Program;
use crate::state::{NameDue, SUCCEED, is_prev_of};

/// How long after the ok answer the spawn's own finish may still be moving the work: only then
/// does the tick take the succession over.
pub(crate) const FINISH_HOLDS: chrono::Duration = chrono::Duration::minutes(2);
/// A succession the hub refused is asked again after this long.
const AGAIN: Duration = Duration::from_secs(300);
/// How many half seconds a finish waits for its replica to show the name taken.
const FOLLOWED: u32 = if cfg!(test) { 4 } else { 20 };

impl Host {
    /// Every succession of this host that its spawn left undone: finished, or, when the
    /// successor is not up to take the name, the old session's pane gets its own name back.
    pub(crate) async fn successions(&self, state: &State, failed: &mut HashMap<String, Instant>) {
        let now = Utc::now();
        for (id, sp) in &state.spawns {
            let r = &sp.request;
            let Handoff::Replaced {
                by,
                name: NameMove::Due,
                ..
            } = &sp.handoff
            else {
                continue;
            };
            if r.host != self.cfg.host
                || r.session != self.cfg.session
                || state.spawn_entry_of(&r.agent).map(|(i, _)| i) != Some(id)
            {
                continue;
            }
            let Some(due) = state.name_due(&r.agent) else {
                self.name_back(state, &r.agent).await;
                continue;
            };
            let finishing = state
                .spawn_of(by)
                .and_then(|s| s.answered())
                .is_some_and(|at| now - at < FINISH_HOLDS);
            if finishing || failed.get(id).is_some_and(|t| t.elapsed() < AGAIN) {
                continue;
            }
            match self.succeed(state, &due).await {
                Ok(()) => {
                    failed.remove(id);
                }
                Err(e) => {
                    failed.insert(id.clone(), Instant::now());
                    eprintln!(
                        "agent-fleet host: {} does not take the name {} yet (retried): {e:#}",
                        due.successor, due.name
                    );
                }
            }
        }
    }

    /// Gives `due.successor` the name. Refused, everything is as it was. An unreachable hub
    /// leaves the old pane under its `-prev` name: the next pass finishes, or puts it back.
    pub(crate) async fn succeed(&self, state: &State, due: &NameDue) -> Result<()> {
        let prev = state
            .prev_id(&due.name)
            .with_context(|| format!("no free name for the earlier session of {}", due.name))?;
        let pane = state
            .agents
            .get(&due.successor)
            .and_then(|a| a.pane.clone())
            .with_context(|| format!("{} is in no pane", due.successor))?;
        let e = self.presence(Known::AgentRenamed(AgentRenamed {
            agent: due.name.clone(),
            pane,
            from: Some(due.successor.clone()),
            rule: SUCCEED.into(),
            prev: Some(prev.clone()),
        }));
        // What the hub would refuse now is not worth a pane rename and its undoing.
        if let Some(why) = state.refuses_succession(&e.clone().into_event()) {
            bail!(why);
        }
        let held = state.agents.get(&due.name);
        let old = held.and_then(|a| a.pane.clone());
        // The name is taken only from a session that cannot go on outside its pane (#2506):
        // there it would still write as the name.
        if let Some(pane) = held.and_then(|a| self.movable_pane(a)) {
            self.end_noted(&due.name, pane, Duration::ZERO)
                .await
                .map_err(crate::ended::NotProved::why)
                .with_context(|| format!("{} may run on outside its pane", due.name))?;
        }
        if let Some(old) = &old {
            self.name_pane(old, short(&prev)).await?;
        }
        let sent = self.client.write_unspooled(&e).await;
        if let (Err(e), Some(old)) = (&sent, &old)
            && e.downcast_ref::<Refused>().is_some()
        {
            // A failure here is put right by `name_back` or the next try.
            if let Err(e) = self.name_pane(old, short(&due.name)).await {
                eprintln!("agent-fleet host: {old} keeps the name {prev}: {e:#}");
            }
        }
        sent
    }

    /// [`crate::ended::end_moved`] with what was noted of `agent` before its replacement started.
    pub(crate) async fn end_noted(
        &self,
        agent: &str,
        pane: &str,
        turn: Duration,
    ) -> Result<Vec<String>, crate::ended::NotProved> {
        let noted = self.noted.lock().unwrap().get(agent).cloned();
        crate::ended::end_moved(&self.cfg.mux, pane, noted.as_ref(), turn).await
    }

    /// The pane of `a` here, when its program can move a session away from it and the
    /// multiplexer can tell which processes are the pane's.
    pub(crate) fn movable_pane<'a>(&self, a: &'a crate::state::Agent) -> Option<&'a str> {
        Program::of(a.kind.as_deref()?)?.detaching.as_ref()?;
        let here = a.host == self.cfg.host && self.cfg.mux.names_every_shell();
        a.pane.as_deref().filter(|_| here)
    }

    /// `name` leads on in its own pane: no successor is up. An interrupted succession may have
    /// left the pane under a `-prev` name.
    async fn name_back(&self, state: &State, name: &str) {
        let Some(pane) = state.agents.get(name).and_then(|a| a.pane.clone()) else {
            return;
        };
        let prefix = self.agent_id("");
        let left = self.panes.read().running(&pane).is_some_and(|l| {
            l.agent == name
                && l.name
                    .as_deref()
                    .is_some_and(|n| is_prev_of(&format!("{prefix}{n}"), name))
        });
        if left && let Err(e) = self.name_pane(&pane, short(name)).await {
            eprintln!("agent-fleet host: {pane} is still not named {name} (retried): {e:#}");
        }
    }

    /// herdr calls `pane` `name`, and the host's record says so.
    async fn name_pane(&self, pane: &str, name: &str) -> Result<()> {
        let report = self.next_report.fetch_add(1, Ordering::Relaxed);
        let mut write = self.panes.write().await;
        let params = json!({ "target": pane, "name": name });
        let call = herdr_call(&self.cfg.mux, "agent.rename", params);
        // Timed: this runs under the one pane write permit.
        tokio::time::timeout(Duration::from_secs(10), call)
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("no answer")))
            .with_context(|| format!("rename {pane} to {name}"))?;
        if let Some(mut l) = write.running(pane) {
            l.name = Some(name.to_string());
            l.seen = report;
            write.apply(pane, PaneMove::Detected(l));
        }
        Ok(())
    }

    /// The spawn `r`'s own finish: its agent takes the name `r` asked for, and this host's
    /// replica shows it. A name not taken here is `successions`' to go on with.
    pub(crate) async fn take_name(&self, r: &SpawnRequested) {
        if r.takes_name != Some(true) {
            return;
        }
        let state = match self.client.state().await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("agent-fleet host: {} takes its name later: {e:#}", r.agent);
                return;
            }
        };
        let Some(due) = state
            .current_handoff_target_of_request(r)
            .and_then(|(_, old)| state.name_due(&old.request.agent))
        else {
            return;
        };
        if let Err(e) = self.succeed(&state, &due).await {
            eprintln!(
                "agent-fleet host: {} does not take the name {} yet (retried): {e:#}",
                due.successor, due.name
            );
            return;
        }
        for _ in 0..FOLLOWED {
            if self
                .view()
                .is_ok_and(|v| v.state.current(&due.successor) == due.name)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        eprintln!(
            "agent-fleet host: {} took the name {}, but this host's replica does not show it yet",
            due.successor, due.name
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::super::tests::{FakeHerdr, fake_host, until};
    use super::*;
    use crate::state::RENAME;

    const NAME: &str = "agent:h/s/a";
    const NEXT: &str = "agent:h/s/a-next";

    /// The host and a hub that both hold: `a` up in `w:1` replaced by `a-next`, up in `w:2`,
    /// which asked for the name; `succeeds` is what the hub has of host `h`.
    async fn due(dir: &Path, succeeds: bool, next_up: bool) -> (Arc<Host>, Arc<FakeHerdr>, State) {
        due_at(dir, succeeds, next_up, Arc::default()).await
    }

    /// `due` at a hub that takes no event while `deaf` is set, and still answers reads.
    async fn due_at(
        dir: &Path,
        succeeds: bool,
        next_up: bool,
        deaf: Arc<AtomicBool>,
    ) -> (Arc<Host>, Arc<FakeHerdr>, State) {
        use axum::response::IntoResponse;
        // An empty prompt line: the old pane holds no draft.
        let rule = "─".repeat(20);
        let empty = format!("{rule}\n❯ \n{rule}\n");
        let (_offline, fake, _) = fake_host(dir, "idle", "claude", (&empty, true)).await;
        // herdr names a shell for every live pane; pid 1 holds no session.
        fake.shell_pids.lock().unwrap().insert("w:1".into(), 1);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hub = crate::hub::Hub::new(Store::open(&dir.join("hub.db")).unwrap()).unwrap();
        let app = crate::hub::scoped_router(hub, crate::hub::Tokens::new("t".into()));
        let app = app.layer(axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                let refuse = deaf.load(Ordering::Relaxed) && req.method() == "POST";
                async move {
                    match refuse {
                        true => axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response(),
                        false => next.run(req).await,
                    }
                }
            },
        ));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Arc::new(Host::new(
            Config {
                host: "h".into(),
                session: "s".into(),
                mux: crate::mux::Mux::herdr(dir.join("herdr.sock")),
                replica: dir.join("replica-hubbed.db"),
                data_dir: dir.to_path_buf(),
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
            },
            Client::new(&base, "t".into(), dir.join("spool-hubbed.jsonl")),
            Store::open(&dir.join("replica-hubbed.db")).unwrap(),
        ));
        let mut state = State::default();
        let mut at = Utc::now() - chrono::Duration::minutes(5);
        let mut write = async |body: Known, re: Option<&str>| {
            let mut e = host.presence(body);
            e.re = re.map(Into::into);
            at += chrono::Duration::seconds(1);
            e.ts = at;
            host.client.write_unspooled(&e).await.unwrap();
            state.apply(&e.clone().into_event());
            e.id
        };
        let health = json!({
            "host": "h", "disk_free": 1, "disk_total": 1, "agents": 1, "renames": true,
            "succeeds": succeeds });
        write(
            Known::HostHealth(serde_json::from_value(health).unwrap()),
            None,
        )
        .await;
        for (agent, pane, replaces) in [(NAME, "w:1", None), (NEXT, "w:2", Some(NAME))] {
            let mut r: SpawnRequested = serde_json::from_value(json!({
                "name": short(agent), "agent": agent, "host": "h", "session": "s",
                "repo": "o/r", "branch": "b", "profile": "p", "brief": "x", "why": "t"
            }))
            .unwrap();
            r.replaces = replaces.map(Into::into);
            r.takes_name = replaces.map(|_| true);
            r.lead = replaces.map(|_| "agent:h/s/lead".into());
            let asked = write(Known::SpawnRequested(Box::new(r)), None).await;
            if next_up || agent == NAME {
                let up = AgentUp {
                    agent: agent.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Idle,
                    pane: Some(pane.into()),
                };
                write(Known::AgentUp(up), None).await;
                let info =
                    json!({ "name": short(agent), "agent": "claude", "agent_status": "idle" });
                host.agent_up(pane, &info).await;
            }
            let answer = SpawnResult {
                branch: None,
                agent: agent.into(),
                ok: true,
                pane: Some(pane.into()),
                worktree: None,
                error: None,
                model: None,
            };
            write(Known::SpawnResult(answer), Some(&asked)).await;
        }
        fake.renames.lock().unwrap().clear();
        (host, fake, state)
    }

    /// The replica of `host` holds what the hub holds.
    async fn replicate(host: &Host) {
        for e in &host.client.events_after(None).await.unwrap() {
            host.replica.lock().unwrap().append(e).unwrap();
        }
    }

    /// The end of the successor's spawn, and the presence pass that reports the old session
    /// down, as `agent`, once its pane is closed.
    async fn finish(host: &Arc<Host>, fake: &Arc<FakeHerdr>, state: &State, agent: &str) {
        fake.names.lock().unwrap().insert("w:1".into(), "a".into());
        let down = async {
            assert!(until(|| !fake.closed.lock().unwrap().is_empty()).await);
            let down = Known::AgentDown(AgentDown {
                agent: agent.into(),
                reason: None,
                session: None,
            });
            let down = host.presence(down);
            while host.client.write_unspooled(&down).await.is_err() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let sp = state.spawn_of(NEXT).unwrap();
        tokio::join!(crate::spawn::finish_up(host, sp, true), down);
        assert_eq!(*fake.closed.lock().unwrap(), ["w:1"], "the old pane closes");
    }

    /// A handoff's normal end: the name is taken, and the old session closes as `-prev`.
    #[tokio::test]
    async fn the_finish_of_a_spawn_takes_the_name_and_closes_the_old_session() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, state) = due(dir.path(), true, true).await;
        replicate(&host).await;
        tokio::spawn(host.clone().sync_loop());
        finish(&host, &fake, &state, "agent:h/s/a-prev").await;
        assert_eq!(renames(&fake)[0], pair("w:1", "a-prev"));
        let hub = host.client.state().await.unwrap();
        assert_eq!(hub.agents[NAME].pane.as_deref(), Some("w:2"));
        assert!(!hub.agents.contains_key("agent:h/s/a-prev"));
        assert_eq!(hub.current(NEXT), NAME);
    }

    /// #3075: the workspace of a lead that was taken in is a person's and keeps its label when
    /// the successor takes the name; one its spawn made takes the `-prev` name.
    #[tokio::test]
    async fn a_succession_leaves_the_label_of_a_taken_in_agents_workspace() {
        for (taken_in, want) in [(true, "a"), (false, "a-prev")] {
            let dir = tempfile::tempdir().unwrap();
            let (host, fake, mut state) = due(dir.path(), true, true).await;
            let spawn = state.spawns.values_mut().find(|s| s.request.agent == NAME);
            spawn.unwrap().adopted = taken_in;
            let workspaces = [("w".to_string(), "a".to_string())];
            fake.workspaces.lock().unwrap().extend(workspaces);
            let due = state.name_due(NAME).unwrap();
            let prev = state.prev_id(NAME).unwrap();
            state.apply(
                &host
                    .presence(Known::AgentRenamed(AgentRenamed {
                        agent: NAME.into(),
                        pane: "w:2".into(),
                        from: Some(due.successor),
                        rule: SUCCEED.into(),
                        prev: Some(prev.clone()),
                    }))
                    .into_event(),
            );
            assert_eq!(state.adopted(&prev), taken_in);
            host.renamed(&state, &mut HashMap::new()).await;
            assert!(
                renames(&fake).contains(&pair("w:1", "a-prev")),
                "{taken_in}"
            );
            assert_eq!(fake.workspaces.lock().unwrap()["w"], want, "{taken_in}");
        }
    }

    /// The hub takes no event after the pane rename: the old session, in a pane named `-prev`
    /// with its records still under the name, closes all the same, and the tick finishes.
    #[tokio::test]
    async fn an_event_write_that_fails_after_the_pane_rename_still_closes_the_old_session() {
        let dir = tempfile::tempdir().unwrap();
        let deaf = Arc::new(AtomicBool::new(false));
        let (host, fake, state) = due_at(dir.path(), true, true, deaf.clone()).await;
        replicate(&host).await;
        deaf.store(true, Ordering::Relaxed);
        let hears = async {
            until(|| !fake.closed.lock().unwrap().is_empty()).await;
            deaf.store(false, Ordering::Relaxed);
        };
        tokio::join!(hears, finish(&host, &fake, &state, NAME));
        assert_eq!(renames(&fake), [pair("w:1", "a-prev")]);
        let hub = host.client.state().await.unwrap();
        assert_eq!(hub.current(NEXT), NEXT, "not taken yet");
        assert!(!hub.agents.contains_key(NAME), "the old session is down");
        // #1381: the lead goes on with the name, and nothing tells it to retire that.
        let told: Vec<&str> = hub.mail.values().map(|m| m.msg.text.as_str()).collect();
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("Address it as a all along"), "{told:?}");
        assert!(!told[0].contains("retire"), "{told:?}");
        host.successions(&hub, &mut HashMap::new()).await;
        let hub = host.client.state().await.unwrap();
        assert_eq!(hub.agents[NAME].pane.as_deref(), Some("w:2"));
    }

    /// The hub took the event and this host's replica does not show it in time.
    #[tokio::test]
    async fn a_replica_that_lags_behind_the_succession_still_closes_the_old_session() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, state) = due(dir.path(), true, true).await;
        replicate(&host).await;
        finish(&host, &fake, &state, "agent:h/s/a-prev").await;
        assert_eq!(host.view().unwrap().state.current(NEXT), NEXT, "it lags");
        let hub = host.client.state().await.unwrap();
        assert_eq!(hub.agents[NAME].pane.as_deref(), Some("w:2"));
        assert!(!hub.agents.contains_key("agent:h/s/a-prev"));
    }

    fn renames(fake: &FakeHerdr) -> Vec<(String, String)> {
        std::mem::take(&mut *fake.renames.lock().unwrap())
    }

    fn pair(pane: &str, name: &str) -> (String, String) {
        (pane.into(), name.into())
    }

    fn holds(host: &Host, pane: &str) -> (String, Option<String>) {
        let panes = host.panes.read();
        let l = panes.running(pane).unwrap();
        (l.agent.clone(), l.name.clone())
    }

    /// The whole way: the old pane leaves the name, the hub moves the records, and this host's
    /// records and the successor's pane follow the fold.
    #[tokio::test]
    async fn the_old_pane_leaves_the_name_before_the_successor_has_it() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, state) = due(dir.path(), true, true).await;
        host.successions(&state, &mut HashMap::new()).await;
        assert_eq!(renames(&fake), [pair("w:1", "a-prev")]);
        let hub = host.client.state().await.unwrap();
        assert_eq!(hub.agents[NAME].pane.as_deref(), Some("w:2"));
        assert_eq!(hub.agents["agent:h/s/a-prev"].pane.as_deref(), Some("w:1"));

        // Until this host follows, nothing for the name is typed into the old pane.
        assert_eq!(holds(&host, "w:1").0, NAME);
        assert!(hub.earlier_pane(NAME, "w:1") && !hub.earlier_pane(NAME, "w:2"));
        let old_key = host.key_of(NAME);
        host.renamed(&hub, &mut HashMap::new()).await;
        assert_eq!(
            holds(&host, "w:1"),
            ("agent:h/s/a-prev".into(), Some("a-prev".into()))
        );
        assert_eq!(holds(&host, "w:2"), (NAME.into(), Some("a".into())));
        assert_eq!(renames(&fake).last(), Some(&pair("w:2", "a")));
        assert!(
            !host.key_of(NAME).same(&old_key),
            "a ring to the old session is none to the new one"
        );
        // Settled: the next tick asks herdr for nothing.
        host.successions(&hub, &mut HashMap::new()).await;
        host.renamed(&hub, &mut HashMap::new()).await;
        assert_eq!(renames(&fake), []);
    }

    /// The hub refuses what this host's own state allowed: the old pane gets its name back.
    #[tokio::test]
    async fn a_succession_the_hub_refuses_gives_the_old_pane_its_name_back() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, mut state) = due(dir.path(), false, true).await;
        // Refused here already: herdr is not asked for anything.
        let mut failed = HashMap::new();
        host.successions(&state, &mut failed).await;
        assert_eq!(renames(&fake), []);
        assert_eq!(failed.len(), 1);
        state.follows_successions("h", true);
        host.successions(&state, &mut failed).await;
        assert_eq!(renames(&fake), [], "asked again only after a while");
        host.successions(&state, &mut HashMap::new()).await;
        assert_eq!(renames(&fake), [pair("w:1", "a-prev"), pair("w:1", "a")]);
        assert_eq!(holds(&host, "w:1"), (NAME.into(), Some("a".into())));
        let hub = host.client.state().await.unwrap();
        assert_eq!(hub.agents[NAME].pane.as_deref(), Some("w:1"));
    }

    /// #2923: refused before any pane is renamed, both with the name up in the successor's
    /// pane and with a state that cannot be renamed in.
    #[tokio::test]
    async fn a_succession_that_is_done_or_cannot_fold_renames_no_pane() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, state) = due(dir.path(), true, true).await;
        let due = state.name_due(NAME).unwrap();
        let mut there = state.clone();
        let up = AgentUp {
            agent: NAME.into(),
            host: "h".into(),
            kind: Some("claude".into()),
            state: AgentState::Idle,
            pane: Some("w:2".into()),
        };
        there.apply(&host.presence(Known::AgentUp(up)).into_event());
        let why = host.succeed(&there, &due).await.unwrap_err().to_string();
        assert_eq!(why, "a is up in pane w:2 already");
        let mut broken = state.clone();
        broken.make_unreadable();
        let why = host.succeed(&broken, &due).await.unwrap_err().to_string();
        assert!(why.contains("does not read back"), "{why}");
        assert_eq!(renames(&fake), []);
    }

    /// The host died after the pane rename and before the event: the next tick finishes.
    #[tokio::test]
    async fn a_succession_cut_off_after_the_pane_rename_is_finished_by_the_next_tick() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, state) = due(dir.path(), true, true).await;
        host.name_pane("w:1", "a-prev").await.unwrap();
        renames(&fake);
        host.successions(&state, &mut HashMap::new()).await;
        let hub = host.client.state().await.unwrap();
        assert_eq!(hub.agents[NAME].pane.as_deref(), Some("w:2"));
        assert_eq!(hub.current(NEXT), NAME);
    }

    /// The same, and the successor is gone by then: the old session leads on under its name.
    #[tokio::test]
    async fn a_pane_left_as_prev_with_no_successor_up_gets_its_name_back() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, state) = due(dir.path(), true, false).await;
        assert_eq!(state.name_due(NAME), None);
        host.name_pane("w:1", "a-prev").await.unwrap();
        renames(&fake);
        host.successions(&state, &mut HashMap::new()).await;
        assert_eq!(renames(&fake), [pair("w:1", "a")]);
        host.successions(&state, &mut HashMap::new()).await;
        assert_eq!(renames(&fake), [], "once");
    }

    /// `rename` alone keeps the counters as they were.
    #[tokio::test]
    async fn a_plain_rename_keeps_the_ring_key() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, mut state) = due(dir.path(), true, false).await;
        let key = host.key_of(NAME);
        let mut e = host.presence(Known::AgentRenamed(AgentRenamed {
            agent: "agent:h/s/b".into(),
            pane: "w:1".into(),
            from: Some(NAME.into()),
            rule: RENAME.into(),
            prev: None,
        }));
        e.actor = Actor {
            kind: ActorKind::Agent,
            id: NAME.into(),
        };
        state.apply(&e.into_event());
        host.renamed(&state, &mut HashMap::new()).await;
        let now = host.key_of("agent:h/s/b");
        assert_eq!((now.session, now.life), (key.session, key.life));
    }

    /// A tell sent while the successor has the name to take waits: the old session, idle in its
    /// pane, is not rung for it. With no successor up the same tell is typed there.
    #[tokio::test]
    async fn no_pane_is_rung_for_a_name_that_is_about_to_move() {
        let tell_it = async |dir: &Path, next_up: bool| {
            let (host, fake, state) = due(dir, true, next_up).await;
            for e in &host.client.events_after(None).await.unwrap() {
                host.replica.lock().unwrap().append(e).unwrap();
            }
            let tell = super::super::tests::tell("GO").into_event();
            host.replica.lock().unwrap().append(&tell).unwrap();
            tokio::spawn(host.clone().delivery_loop());
            host.wake.notify_one();
            (fake, state)
        };
        let (held, rung) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (quiet, state) = tell_it(held.path(), true).await;
        let now = state.spawn_of(NEXT).unwrap().answered().unwrap();
        assert!(state.rings_held(NAME, now));
        let later = now + chrono::Duration::hours(1);
        assert!(!state.rings_held(NAME, later), "not for ever");

        let (rings, _) = tell_it(rung.path(), false).await;
        let typed = || !rings.prompts.lock().unwrap().is_empty();
        assert!(super::super::tests::until(typed).await, "the control rings");
        assert!(quiet.prompts.lock().unwrap().is_empty());
    }
}
