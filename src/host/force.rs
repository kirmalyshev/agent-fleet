//! The forced handover of a lead (#2506), off unless the machine's `[coordinator]
//! force_lead_handover` says so: a lead that read the ask to hand itself over, did not, and sits
//! at rest is handed over by its host. What the log says is `rotate::force_refusal`; what only
//! this machine knows is asked here. Anything that cannot be proven refuses.

use std::path::Path;

use chrono::{DateTime, Duration, Utc};

use super::Host;
use crate::rotate::LeadRead;
use crate::state::{Spawn, State};

/// A person's words to a lead hold its forced handover this long.
const PERSON: Duration = Duration::hours(1);

/// The read cursor may be this much older than the read of the ask: the hook that ends a turn
/// can queue the read and write the cursor a moment later, and a file's time comes from a coarser
/// clock than an event's.
const CURSOR_SLACK: Duration = Duration::seconds(1);

/// Why what was typed in `id`'s pane forbids it. The turn-end hook of a program that can tell a
/// person's words apart writes `said/<id>` at every turn end, and `said/<id>.heard` when a
/// person typed. The cursor is held against the read of the ask: it proves that the turn that
/// read it was looked at for a person's words. The `.still` mark is written before the turn's
/// reads (`signal::before_send`), so it is held against the sending: a cursor not older than the
/// read proves that the hook of that turn ran past the mark, so the mark tells of that turn.
fn typed_refusal(
    data: &Path,
    id: &str,
    kind: &str,
    ask: LeadRead,
    now: DateTime<Utc>,
) -> Option<&'static str> {
    if crate::program::Program::of(kind)
        .and_then(|p| p.typed)
        .is_none()
    {
        return Some("its program cannot tell whether a person spoke to it");
    }
    let written = |file: &Path| -> Option<DateTime<Utc>> {
        Some(std::fs::metadata(file).ok()?.modified().ok()?.into())
    };
    let cursor = data.join("said").join(crate::signal::file_part(id));
    if written(&cursor).is_none_or(|at| at + CURSOR_SLACK < ask.read) {
        return Some("no turn of it since it read the ask was read for a person's words");
    }
    if written(&crate::signal::heard_file(&cursor)).is_some_and(|at| now - at < PERSON) {
        return Some("a person spoke to it within the hour");
    }
    written(&crate::signal::still_file(data, id))
        .is_none_or(|at| at < ask.sent)
        .then_some("its last turn did not end with nothing running in the background")
}

/// The mark that a handoff request is a forced one, by the request's id. A file, so that a
/// host started again in between still knows.
fn mark_of(data: &Path, request: &str) -> std::path::PathBuf {
    data.join("forced").join(crate::signal::file_part(request))
}

fn mark(data: &Path, request: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(data.join("forced"))?;
    std::fs::write(mark_of(data, request), "")
}

fn unmark(data: &Path, request: &str) {
    let _ = std::fs::remove_file(mark_of(data, request));
}

/// How long the `said` files of an agent that is not up are kept.
const SAID_KEPT: Duration = Duration::days(7);

/// Drops the read cursor and the two marks beside it of each agent that is not up and left them
/// alone for [`SAID_KEPT`]: retired, or gone by any other way. One taken up again is read from
/// its last turn.
fn drop_old_said(data: &Path, state: &State, now: DateTime<Utc>) {
    let Ok(files) = std::fs::read_dir(data.join("said")) else {
        return;
    };
    let up: std::collections::HashSet<String> = state
        .agents
        .keys()
        .map(|id| crate::signal::file_part(id))
        .collect();
    for entry in files.flatten() {
        let name = entry.file_name();
        // A `file_part` holds no dot: what follows one is the mark's kind.
        let agent = name.to_str().and_then(|n| n.split('.').next());
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|at| now - DateTime::<Utc>::from(at) >= SAID_KEPT);
        if old && agent.is_some_and(|a| !up.contains(a)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// A mark whose request the log still lacks after this long was never written.
const UNWRITTEN: Duration = Duration::hours(1);

/// Whether `request` is forced. A mark that cannot be read counts as there.
fn marked(data: &Path, request: &str) -> bool {
    !matches!(std::fs::metadata(mark_of(data, request)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// Whether any request of this host may be a forced one.
fn any_marked(data: &Path) -> bool {
    match std::fs::read_dir(data.join("forced")) {
        Ok(mut entries) => entries.next().is_some(),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

impl Host {
    /// Why the forced handover `request` must not go on now: the pass's own refusal, asked
    /// again. `None` for a handover somebody asked for, and for one still allowed. `old` is
    /// the agent being replaced.
    pub(crate) async fn forced_refused(&self, request: &str, old: &str) -> Option<&'static str> {
        if !marked(&self.cfg.data_dir, request) {
            return None;
        }
        let Ok(view) = self.view() else {
            return Some("the log cannot be read");
        };
        self.force_refused(&view.state, old, Utc::now()).await.err()
    }

    /// The same for the request that started `sp`'s agent, where only the spawn is at hand.
    pub(crate) async fn forced_refused_of(&self, sp: &Spawn) -> Option<&'static str> {
        if !any_marked(&self.cfg.data_dir) {
            return None;
        }
        let replaces = sp.request.replaces.as_deref()?;
        let found = self.view().ok().and_then(|v| {
            let id = v
                .state
                .spawns
                .iter()
                .find(|(_, s)| s.request == sp.request)?
                .0;
            Some((id.clone(), v.state.replaced_agent(replaces).to_string()))
        });
        let Some((request, old)) = found else {
            return Some("the log cannot tell whether this handover was forced");
        };
        self.forced_refused(&request, &old).await
    }

    /// Whether the request that started `sp`'s agent is a forced handover, or may be one.
    pub(crate) fn is_forced(&self, sp: &Spawn) -> bool {
        if !any_marked(&self.cfg.data_dir) || sp.request.replaces.is_none() {
            return false;
        }
        let Ok(view) = self.view() else { return true };
        let mine = view
            .state
            .spawns
            .iter()
            .find(|(_, s)| s.request == sp.request);
        mine.is_none_or(|(id, _)| marked(&self.cfg.data_dir, id))
    }

    /// The handover `sp` asked for is over: its mark goes.
    pub(crate) fn forced_over(&self, sp: &Spawn) {
        if !any_marked(&self.cfg.data_dir) {
            return;
        }
        let Ok(view) = self.view() else { return };
        for (id, s) in &view.state.spawns {
            if s.request == sp.request {
                let _ = std::fs::remove_file(mark_of(&self.cfg.data_dir, id));
            }
        }
    }

    /// Drops the mark of each request that was answered failed, and of each that was never
    /// written.
    fn drop_dead_marks(&self, state: &State, now: DateTime<Utc>) {
        if !any_marked(&self.cfg.data_dir) {
            return;
        }
        let Ok(marks) = std::fs::read_dir(self.cfg.data_dir.join("forced")) else {
            return;
        };
        for entry in marks.flatten() {
            let written = entry.metadata().and_then(|m| m.modified()).ok();
            let id = entry.file_name();
            let dead = match id.to_str().and_then(|id| state.spawns.get(id)) {
                Some(sp) => sp.result().is_some_and(|r| !r.ok),
                None => written.is_some_and(|at| now - DateTime::<Utc>::from(at) >= UNWRITTEN),
            };
            if dead {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Why this host does not hand lead `id` over now.
    pub(super) async fn force_refused(
        &self,
        state: &State,
        id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), &'static str> {
        let sizes = crate::rotate::context_sizes(state, &self.cfg.host, &self.cfg.data_dir, now);
        let ask = crate::rotate::force_refusal(state, id, sizes.get(id), now)?;
        let Some(a) = state.agents.get(id) else {
            return Err("it is not up");
        };
        let kind = a.kind.as_deref().unwrap_or_default();
        if let Some(why) = typed_refusal(&self.cfg.data_dir, id, kind, ask, now) {
            return Err(why);
        }
        if state
            .detached
            .values()
            .any(|d| d.host == self.cfg.host && d.agent == id && crate::scan::alive(d.pid))
        {
            return Err("a background job of it still runs");
        }
        let Some(pane) = a.pane.as_deref() else {
            return Err("it has no pane");
        };
        crate::retire::pane_quiet(&self.cfg.mux, a, pane).await
    }

    /// One pass: at most one lead of this host is handed over.
    pub(super) async fn force_handovers(&self) {
        if let Ok(view) = self.view() {
            self.drop_dead_marks(&view.state, Utc::now());
            drop_old_said(&self.cfg.data_dir, &view.state, Utc::now());
        }
        let on = self.cfg.config_dir.as_deref().is_some_and(|d| {
            crate::fleet_config::coordinator_config(d).is_ok_and(|c| c.force_lead_handover)
        });
        if !on {
            return;
        }
        let Ok(view) = self.view() else { return };
        let state = &view.state;
        if crate::rotate::lead_handover_open(state) {
            return;
        }
        let Some(dir) = self.cfg.config_dir.as_deref() else {
            return;
        };
        let Ok(machine) = crate::fleet_config::lead_rotate_at_tokens(dir) else {
            return;
        };
        let now = Utc::now();
        let sizes = crate::rotate::context_sizes(state, &self.cfg.host, &self.cfg.data_dir, now);
        let checkouts = self.cfg.checkouts_now().unwrap_or_default();
        let limit = |id: &str| crate::rotate::lead_limit(state, id, machine, &checkouts);
        for id in crate::rotate::leads_worn(state, &sizes, &self.cfg.host, &limit) {
            if let Err(why) = self.force_refused(state, &id, now).await {
                if self.force_said.lock().unwrap().insert((id.clone(), why)) {
                    eprintln!("agent-fleet host: {id}: not handed over by force: {why}");
                }
                continue;
            }
            let Some((old_spawn, sp)) = state.spawn_entry_of(&id) else {
                continue;
            };
            let note = "it read the ask to hand itself over, did not, and was at rest: its host \
                        handed it over. It wrote no handover: read its task list and its tells";
            let data = &self.cfg.data_dir;
            match crate::handoff::hand_off_noting(
                self,
                state,
                old_spawn,
                sp,
                &sp.request.profile,
                note,
                crate::handoff::Why::Worn,
                |request| Ok(mark(data, request)?),
                |request| unmark(data, request),
            )
            .await
            {
                Ok(()) => eprintln!("agent-fleet host: {id}: handed over by force"),
                Err(e) => eprintln!("agent-fleet host: {id}: forced handover: {e:#}"),
            }
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_said_files_of_an_agent_that_is_gone_go_after_a_week() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        std::fs::create_dir_all(data.join("said")).unwrap();
        let cursor = data
            .join("said")
            .join(crate::signal::file_part("agent:h/s/gone"));
        let files = [cursor.clone(), crate::signal::heard_file(&cursor)];
        for f in &files {
            std::fs::write(f, "").unwrap();
        }
        drop_old_said(data, &State::default(), Utc::now());
        assert!(files.iter().all(|f| f.exists()), "lately written");
        drop_old_said(data, &State::default(), Utc::now() + Duration::days(8));
        assert!(!files.iter().any(|f| f.exists()));
    }

    #[test]
    fn without_proof_that_no_person_spoke_nothing_is_forced() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let now = Utc::now();
        let asked = now - Duration::minutes(5);
        let asked = LeadRead {
            sent: asked,
            read: asked,
        };
        let id = "agent:h/s/lead";
        let refusal = |kind: &str| typed_refusal(data, id, kind, asked, now);
        assert!(refusal("grok").is_some_and(|w| w.contains("cannot tell")));
        assert!(refusal("claude").is_some_and(|w| w.contains("no turn")));
        std::fs::create_dir_all(data.join("said")).unwrap();
        let cursor = data.join("said").join(crate::signal::file_part(id));
        std::fs::write(&cursor, "").unwrap();
        assert!(refusal("claude").is_some_and(|w| w.contains("in the background")));
        std::fs::write(crate::signal::still_file(data, id), "").unwrap();
        assert_eq!(refusal("claude"), None);
        std::fs::write(crate::signal::heard_file(&cursor), "").unwrap();
        assert!(refusal("claude").is_some_and(|w| w.contains("a person spoke")));
        let later = now + Duration::hours(2);
        assert_eq!(typed_refusal(data, id, "claude", asked, later), None);
    }

    use crate::event::*;
    use crate::spawn::tests::{Stub, busy, checkout, fleet_toml, host_actor, req, run_hubbed};
    use serde_json::json;
    use std::sync::Arc;

    const LEAD: &str = "agent:h/s/dv-7";
    const EMPTY: &str = "────────────────────\n❯ \n────────────────────\n";
    const DRAFT: &str = "────────────────────\n❯ half a sentence\n────────────────────\n";
    const SHELL: &str =
        "✻ Baked for 1s · 1 shell still running\n────────────────────\n❯ \n────────────────────\n";

    /// What a case changes of a lead that may be handed over.
    #[derive(Default)]
    struct Case {
        off: bool,
        unread_ask: bool,
        /// A tell to the lead: who, which kind, and whether it read it.
        tell: Option<(&'static str, &'static str, bool)>,
        typed: bool,
        screen: Option<&'static str>,
        unreadable: bool,
        job: bool,
        /// Its last turn left something running in the background.
        subagent: bool,
    }

    async fn put(host: &Host, mut e: Event, minutes_ago: i64) -> String {
        e.ts = Utc::now() - Duration::minutes(minutes_ago);
        // A host writes no person's event: the hub does, and the replica takes it from there.
        if e.actor.kind != ActorKind::Human {
            crate::spawn::tests::write_replayed(host, &e).await;
        }
        host.replica.lock().unwrap().append(&e).unwrap();
        e.id
    }

    fn by(actor: &str, body: Known) -> Event {
        let kind = match actor.split(':').next() {
            Some("human") => ActorKind::Human,
            Some("host") => ActorKind::Host,
            _ => ActorKind::Agent,
        };
        let id = actor.to_string();
        Envelope::new(Actor { kind, id }, "p", body).into_event()
    }

    fn tell(from: &str, kind: &str, reference: &str) -> Event {
        by(
            from,
            Known::MsgSent(MsgSent {
                to: LEAD.into(),
                kind: kind.into(),
                reference: reference.into(),
                text: "t".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        )
    }

    /// A claude domain-lead past its limit that read the ask two hours ago and rests since,
    /// on a host with the switch on; then what `case` changes.
    async fn lead(dir: &Path, case: &Case) -> (Arc<Host>, Arc<Stub>) {
        let tree = dir.join("existing");
        std::fs::create_dir(&tree).unwrap();
        let co = checkout(dir);
        fleet_toml(&co);
        std::fs::write(co.join(".agent-fleet/b.md"), "brief").unwrap();
        let machine = dir.join("machine");
        std::fs::create_dir(&machine).unwrap();
        let switch = !case.off;
        std::fs::write(
            machine.join("fleet.toml"),
            format!("[coordinator]\nforce_lead_handover = {switch}\n"),
        )
        .unwrap();
        let screen = |text: &str| json!({"result": {"type": "pane_read", "read": {"text": text}}});
        let mut script = vec![
            (
                "workspace.create",
                vec![crate::spawn::tests::ws_created(tree.to_str().unwrap())],
            ),
            (
                "agent.get",
                vec![json!({"result": {"agent":
                    {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}})],
            ),
        ];
        let read = match case.unreadable {
            true => json!({"error": {"code": "x", "message": "no"}}),
            false => screen(case.screen.unwrap_or(EMPTY)),
        };
        script.push(("agent.read", vec![read]));
        let (mut host, stub) = run_hubbed(dir, &script).await;
        Arc::get_mut(&mut host).unwrap().cfg.config_dir = Some(machine);

        let mut r = req(Some(tree.to_str().unwrap().into()));
        r.level = Some(Level::DomainLead);
        r.profile = "sonnet".into();
        let asked = by("agent:h/s/me", Known::SpawnRequested(Box::new(r)));
        let spawn = put(&host, asked, 600).await;
        let answered = by(
            &host_actor().id,
            Known::SpawnResult(SpawnResult {
                branch: Some("dv-7".into()),
                agent: LEAD.into(),
                ok: true,
                pane: Some("w9:p1".into()),
                worktree: Some(tree.to_str().unwrap().into()),
                error: None,
                model: None,
            }),
        );
        let answered = Event {
            re: Some(spawn),
            ..answered
        };
        put(&host, answered, 599).await;
        let up = by(
            &host_actor().id,
            Known::AgentUp(AgentUp {
                agent: LEAD.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: Some("w9:p1".into()),
            }),
        );
        let session = put(&host, up, 100).await;
        let role = Known::AgentRole(AgentRole {
            agent: LEAD.into(),
            level: Some(Level::DomainLead),
            lead: Some("agent:h/s/me".into()),
            domain: None,
        });
        put(&host, by("agent:h/s/me", role), 100).await;
        let usage = serde_json::from_value(json!({
            "agent": LEAD, "context_tokens": 900_000, "session": session,
            "context_session": "claude-1",
        }))
        .unwrap();
        put(&host, by(&host_actor().id, Known::AgentUsage(usage)), 100).await;
        // A claude's ask names its own session, which is not the id of its `agent.up`.
        let ask = crate::rotate::lead_rotate_ref("claude-1");
        let ask = put(&host, tell(&host_actor().id, "ROTATE", &ask), 130).await;
        if !case.unread_ask {
            let read = Event {
                re: Some(ask),
                ..by(LEAD, Known::MsgRead(MsgRead {}))
            };
            put(&host, read, 120).await;
        }
        if let Some((from, kind, read)) = case.tell {
            let id = put(&host, tell(from, kind, "r"), 10).await;
            if read {
                let read = Event {
                    re: Some(id),
                    ..by(LEAD, Known::MsgRead(MsgRead {}))
                };
                put(&host, read, 9).await;
            }
        }
        std::fs::create_dir_all(dir.join("said")).unwrap();
        let cursor = dir.join("said").join(crate::signal::file_part(LEAD));
        std::fs::write(&cursor, "").unwrap();
        if !case.subagent {
            std::fs::write(crate::signal::still_file(dir, LEAD), "").unwrap();
        }
        if case.typed {
            std::fs::write(crate::signal::heard_file(&cursor), "").unwrap();
        }
        if case.job {
            let job = serde_json::from_value(json!({
                "host": "h", "agent": LEAD, "pid": std::process::id(), "started": Utc::now(),
            }))
            .unwrap();
            put(&host, by(LEAD, Known::ProcessDetached(job)), 5).await;
        }
        (host, stub)
    }

    /// The replacements asked for so far, as (request id, its spawn).
    fn replacements(host: &Host) -> Vec<(String, Spawn)> {
        let view = host.view().unwrap();
        let all = view.state.spawns.iter();
        all.filter(|(_, s)| s.request.replaces.is_some())
            .map(|(id, s)| (id.clone(), s.clone()))
            .collect()
    }

    fn set_written(file: &std::path::Path, time: chrono::DateTime<Utc>) {
        let file = std::fs::File::options().write(true).open(file).unwrap();
        file.set_modified(time.into()).unwrap();
    }

    #[test]
    fn the_mark_is_held_against_the_sending_and_the_cursor_against_the_read() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let ms = Duration::milliseconds;
        let read = Utc::now() - Duration::hours(2);
        let ask = LeadRead {
            sent: read - ms(3000),
            read,
        };
        let cursor = data.join("said").join(crate::signal::file_part(LEAD));
        let still = crate::signal::still_file(data, LEAD);
        std::fs::create_dir_all(data.join("said")).unwrap();
        std::fs::write(&cursor, "").unwrap();
        std::fs::write(&still, "").unwrap();
        let why = |cursor_at, still_at| {
            set_written(&cursor, cursor_at);
            set_written(&still, still_at);
            typed_refusal(data, LEAD, "claude", ask, Utc::now())
        };
        assert_eq!(why(read - ms(5), read - ms(5)), None);
        let older = why(read, ask.sent - ms(5)).unwrap();
        assert!(older.contains("in the background"), "{older}");
        let older = why(read - ms(1005), read).unwrap();
        assert!(older.contains("since it read the ask"), "{older}");
    }

    /// The real order of a claude's turn end, its prompt the ask: the mark is written before
    /// the read it is held beside.
    #[test]
    fn a_turn_that_only_reads_the_ask_leaves_what_a_forced_handover_wants() {
        use crate::shown::tests::{assistant, user};
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::client::Paths {
            dir: dir.path().to_path_buf(),
        };
        // A turn lies between the two: a file written now can read older than a clock read now.
        let sent = Utc::now() - Duration::seconds(1);
        let ask = "01J0000000000000000000000A";
        let bell = format!("[fleet host→lead] ROTATE rotate:claude-1: t (ack {ask})");
        let transcript = dir.path().join("t.jsonl");
        std::fs::write(&transcript, user(json!(bell), json!({})) + &assistant("no")).unwrap();
        let input = json!({ "transcript_path": transcript, "background_tasks": [] });
        let hooked = |k: &str| match k {
            "HERDR_ENV" => Some("1".into()),
            "AGENT_FLEET_PROJECT" => Some("p".into()),
            _ => None,
        };
        crate::signal::before_send(&paths, "p", LEAD, "claude", "turn_end", &input, hooked);
        let spool = std::fs::read_to_string(paths.spool()).unwrap();
        let read = spool
            .lines()
            .filter_map(|l| serde_json::from_str::<Event>(l).ok())
            .find(|e| e.re.as_deref() == Some(ask))
            .unwrap_or_else(|| panic!("no read of the ask in {spool}"));
        let ask = LeadRead {
            sent,
            read: read.ts,
        };
        assert_eq!(
            typed_refusal(&paths.dir, LEAD, "claude", ask, Utc::now()),
            None
        );
    }

    #[tokio::test]
    async fn the_pass_asks_for_one_replacement_and_each_condition_stops_it() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _stub) = lead(dir.path(), &Case::default()).await;
        host.force_handovers().await;
        host.force_handovers().await;
        let asked = replacements(&host);
        assert_eq!(asked.len(), 1, "{:?}", host.force_said.lock().unwrap());
        assert!(marked(dir.path(), &asked[0].0));

        let c = Case::default;
        let cases = [
            ("switch off", Case { off: true, ..c() }, ""),
            (
                "ask unread",
                Case {
                    unread_ask: true,
                    ..c()
                },
                "has not read the ask",
            ),
            (
                "answer unread",
                Case {
                    tell: Some(("agent:h/s/x", "ANSWER", false)),
                    ..c()
                },
                "answer it has not read",
            ),
            (
                "person by tell",
                Case {
                    tell: Some(("human:board", "NOTE", true)),
                    ..c()
                },
                "a person spoke",
            ),
            (
                "person typed",
                Case { typed: true, ..c() },
                "a person spoke",
            ),
            (
                "draft",
                Case {
                    screen: Some(DRAFT),
                    ..c()
                },
                "unsent draft",
            ),
            (
                "shell",
                Case {
                    screen: Some(SHELL),
                    ..c()
                },
                "background shell",
            ),
            ("job", Case { job: true, ..c() }, "background job"),
            (
                "subagent",
                Case {
                    subagent: true,
                    ..c()
                },
                "in the background",
            ),
            (
                "no screen",
                Case {
                    unreadable: true,
                    ..c()
                },
                "cannot be read",
            ),
        ];
        for (name, case, why) in cases {
            let dir = tempfile::tempdir().unwrap();
            let (host, _stub) = lead(dir.path(), &case).await;
            host.force_handovers().await;
            assert_eq!(replacements(&host).len(), 0, "{name}");
            let said = host.force_said.lock().unwrap();
            assert_eq!(said.is_empty(), why.is_empty(), "{name}: {said:?}");
            assert!(
                said.iter().all(|(_, w)| w.contains(why)),
                "{name}: {said:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_mark_goes_with_a_request_that_was_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _stub) = lead(
            dir.path(),
            &Case {
                off: true,
                ..Case::default()
            },
        )
        .await;
        let state = host.view().unwrap().state.clone();
        mark(dir.path(), "01NEVERWRITTEN").unwrap();
        host.drop_dead_marks(&state, Utc::now());
        assert!(marked(dir.path(), "01NEVERWRITTEN"), "it may still arrive");
        host.drop_dead_marks(&state, Utc::now() + Duration::hours(2));
        assert!(!marked(dir.path(), "01NEVERWRITTEN"));
    }

    /// The replacement's brief carries the role its predecessor had (#2823).
    #[tokio::test]
    async fn a_handover_gives_a_goal_leads_text_unless_it_leads_the_repository() {
        for (standing, role) in [(false, "role: goal lead"), (true, "role: project lead")] {
            let dir = tempfile::tempdir().unwrap();
            let (host, _stub) = lead(dir.path(), &Case::default()).await;
            if standing {
                let declared = Known::LeadDeclared(LeadDeclared {
                    host: "h".into(),
                    leads: vec![DeclaredLead {
                        repo: "o/r".into(),
                        agent: LEAD.into(),
                        profile: "sonnet".into(),
                        brief: "b.md".into(),
                    }],
                });
                put(&host, by(&host_actor().id, declared), 100).await;
            }
            host.force_handovers().await;
            let brief = replacements(&host).remove(0).1.request.brief;
            assert!(brief.contains(role), "{brief}");
        }
    }

    /// A person types after the request: no replacement is started. Then one types while the
    /// replacement starts: the old pane is not closed, and the lead above hears why.
    #[tokio::test]
    async fn a_person_who_types_after_the_request_keeps_the_old_lead() {
        for while_starting in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (host, stub) = lead(dir.path(), &Case::default()).await;
            host.force_handovers().await;
            let (id, sp) = replacements(&host).remove(0);
            let cursor = dir.path().join("said").join(crate::signal::file_part(LEAD));
            let heard = crate::signal::heard_file(&cursor);
            match while_starting {
                false => std::fs::write(&heard, "").unwrap(),
                true => stub.on(move |method| {
                    if method == "agent.start" {
                        std::fs::write(&heard, "").unwrap();
                    }
                }),
            }
            let state = host.view().unwrap().state.clone();
            crate::spawn::execute(
                &host,
                &id,
                &sp,
                &state,
                busy(&host),
                &mut Default::default(),
            )
            .await;
            let calls = stub.calls();
            assert_eq!(
                calls.contains(&"agent.start".to_string()),
                while_starting,
                "{calls:?}"
            );
            assert!(!calls.contains(&"pane.close".to_string()), "{calls:?}");
            let events = host.replica.lock().unwrap().all().unwrap();
            let said = |needle: &str| {
                events
                    .iter()
                    .any(|e| serde_json::to_string(e).unwrap().contains(needle))
            };
            match while_starting {
                false => assert!(said("the forced handover no longer holds: a person spoke")),
                true => {
                    assert!(said("pane was left open: this handover was the host's own"));
                    assert!(!marked(dir.path(), &id), "the mark goes with the handover");
                }
            }
        }
    }
}
