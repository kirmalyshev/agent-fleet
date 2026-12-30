//! What stands behind a host's `ring_failures`, `herdr_errors` and `write_failures` (#1353):
//! `HostStats.recent`, one entry for each thing that failed, at its latest.

use super::*;
use crate::state::{MUX_SUBJECT, NO_START};

/// How many entries `HostStats.recent` holds.
const KEEP: usize = 10;

/// The counter a failure is of.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Counted {
    Ring,
    Herdr,
    Write,
}

impl Counted {
    fn name(self) -> &'static str {
        match self {
            Counted::Ring => "ring",
            Counted::Herdr => "herdr",
            Counted::Write => "write",
        }
    }
}

impl Host {
    /// Counts one failure and lists it, newest last. It takes the place of an earlier one of
    /// the same kind and subject, so a failure that repeats holds one place of the `KEEP`.
    /// Herdr calls differ by their text too: two calls for one agent are two entries.
    ///
    /// `subject` names what failed; `text` is one of this program's own sentences:
    /// the report never holds an error's words, which may quote a message, a screen or a path.
    pub(crate) fn failed(&self, of: Counted, subject: impl Into<String>, text: &'static str) {
        self.note(of, subject.into(), text.into());
    }

    /// The multiplexer is not reached: the entry the hub refuses spawns by
    /// (`state::MUX_SUBJECT`), until `recovered`. `why` ends the sentence `state::NO_START`
    /// begins, from this program's words and the host's own session name.
    pub(super) fn mux_unreached(&self, why: &str) {
        let text = format!("{NO_START}{why}");
        self.note(Counted::Herdr, MUX_SUBJECT.into(), text);
    }

    fn note(&self, of: Counted, subject: String, text: String) {
        bump(match of {
            Counted::Ring => &self.n.ring_failures,
            Counted::Herdr => &self.n.herdr_errors,
            Counted::Write => &self.n.write_failures,
        });
        let kind = of.name();
        let mut recent = self.n.recent.lock().unwrap();
        recent.retain(|e| {
            e.kind != kind || e.subject != subject || (kind == "herdr" && e.text != text)
        });
        recent.push(HostError {
            at: Utc::now(),
            kind: kind.into(),
            subject,
            text,
            recovered_at: None,
        });
        let over = recent.len().saturating_sub(KEEP);
        recent.drain(..over);
    }

    /// Lists what stands in this host's update (#2374, #2696), for `doctor`, in one entry that
    /// no counter counts; `None` marks it past.
    pub(crate) fn update_says(&self, line: Option<String>) {
        let Some(text) = line else {
            return self.mark(|e| e.kind == crate::state::NO_CHECK);
        };
        let mut recent = self.n.recent.lock().unwrap();
        recent.retain(|e| e.kind != crate::state::NO_CHECK);
        recent.push(HostError {
            at: Utc::now(),
            kind: crate::state::NO_CHECK.into(),
            subject: "update".into(),
            text,
            recovered_at: None,
        });
        let over = recent.len().saturating_sub(KEEP);
        recent.drain(..over);
    }

    /// A later try of `subject` ended well.
    pub(crate) fn recovered(&self, of: Counted, subject: &str) {
        self.mark(|e| e.kind == of.name() && e.subject == subject);
    }

    /// The herdr call that fails with `text` answered for `subject`.
    pub(crate) fn answered(&self, subject: &str, text: &str) {
        self.mark(|e| e.kind == "herdr" && e.subject == subject && e.text == text);
    }

    fn mark(&self, which: impl Fn(&HostError) -> bool) {
        let mut recent = self.n.recent.lock().unwrap();
        for e in recent.iter_mut().filter(|e| which(e)) {
            e.recovered_at.get_or_insert_with(Utc::now);
        }
    }

    /// What a herdr entry about `pane` names: its agent by short name, else the pane. It reads
    /// the pane records, so a holder of their write lock names the agent itself.
    pub(crate) fn subject_of(&self, pane: &str) -> String {
        let panes = self.panes.read();
        panes
            .running(pane)
            .map_or_else(|| pane.into(), |l| short(&l.agent).into())
    }

    /// `agent` left its pane: what has not ended well about it now never will. A lost event
    /// write stays: its subject is the event's type.
    pub(super) fn forget_failures(&self, agent: &str) {
        let subject = short(agent);
        let mut recent = self.n.recent.lock().unwrap();
        recent.retain(|e| e.recovered_at.is_some() || e.kind == "write" || e.subject != subject);
    }

    /// The entries under `old` go on under the agent's new name.
    pub(super) fn rename_failures(&self, old: &str, new: &str) {
        let mut recent = self.n.recent.lock().unwrap();
        for e in recent.iter_mut() {
            if e.kind != "write" && e.subject == old {
                e.subject = new.into();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::{ERROR_WORDS, fake_host, fake_host_at, refusing_hub, tell};

    async fn until(what: impl Fn() -> bool) {
        for _ in 0..400 {
            if what() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("it never happened");
    }

    #[tokio::test]
    async fn a_repeating_failure_holds_one_place_of_the_ten_and_the_newest_stay() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        host.failed(Counted::Ring, "a", "x");
        for _ in 0..50 {
            host.failed(Counted::Herdr, "agent.read w:1", "x");
        }
        let stats = host.stats();
        assert_eq!((stats.ring_failures, stats.herdr_errors), (1, 50));
        let subjects =
            |s: &HostStats| -> Vec<String> { s.recent.iter().map(|e| e.subject.clone()).collect() };
        assert_eq!(subjects(&stats), ["a", "agent.read w:1"]);
        // The same subject under another kind is another failure.
        host.failed(Counted::Write, "a", "x");
        assert_eq!(host.stats().recent.len(), 3);
        for i in 0..KEEP - 1 {
            host.failed(Counted::Herdr, format!("pane {i}"), "x");
        }
        // A repeat moves to the end; the oldest of the others left.
        host.failed(Counted::Write, "a", "x");
        let got = subjects(&host.stats());
        assert_eq!(got.len(), KEEP);
        assert_eq!(got.first().unwrap(), "pane 0");
        assert_eq!(got.last().unwrap(), "a");
    }

    #[tokio::test]
    async fn a_later_good_try_marks_its_own_entry_and_a_new_failure_clears_it() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        host.failed(Counted::Ring, "a", "x");
        host.failed(Counted::Herdr, "a", "x");
        host.recovered(Counted::Ring, "a");
        let got = host.stats().recent;
        assert!(got[0].recovered_at.is_some());
        assert_eq!(got[1].recovered_at, None, "another kind's");
        host.failed(Counted::Ring, "a", "x");
        assert_eq!(host.stats().recent.last().unwrap().recovered_at, None);
    }

    #[tokio::test]
    async fn a_refused_doorbell_is_listed_without_the_errors_words_until_one_goes_through() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        *fake.refuse.lock().unwrap() = true;
        let msg = tell("ASK").into_event();
        host.replica.lock().unwrap().append(&msg).unwrap();
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        until(|| host.stats().ring_failures > 0).await;
        let stats = host.stats();
        assert_eq!(
            (&*stats.recent[0].kind, &*stats.recent[0].subject),
            ("ring", "a")
        );
        let report = serde_json::to_string(&stats).unwrap();
        assert!(!report.contains(ERROR_WORDS), "{report}");
        *fake.refuse.lock().unwrap() = false;
        // herdr's `working` follows the retried prompt.
        until(|| fake.prompts.lock().unwrap().len() > 1).await;
        fake.set("working").await;
        until(|| {
            host.wake.notify_one();
            host.stats()
                .recent
                .iter()
                .any(|e| e.kind == "ring" && e.recovered_at.is_some())
        })
        .await;
    }

    #[tokio::test]
    async fn a_failed_herdr_call_is_listed_without_its_answer_until_it_answers() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        *fake.list.lock().unwrap() = vec![json!({ "pane_id": "w:1", "agent": "claude" })];
        *fake.info_fails.lock().unwrap() = true;
        host.pane_shells().await.unwrap();
        let stats = host.stats();
        assert_eq!(stats.herdr_errors, 1);
        let entry = &stats.recent[0];
        assert_eq!(
            (&*entry.kind, &*entry.subject, entry.recovered_at),
            ("herdr", "a", None)
        );
        let report = serde_json::to_string(&stats).unwrap();
        assert!(!report.contains(ERROR_WORDS), "{report}");
        *fake.info_fails.lock().unwrap() = false;
        host.pane_shells().await.unwrap();
        assert!(host.stats().recent[0].recovered_at.is_some());
    }

    #[tokio::test]
    async fn a_write_the_hub_refuses_is_listed_without_the_hubs_words() {
        let dir = tempfile::tempdir().unwrap();
        let (fake, _herdr, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let base = refusing_hub(Arc::new(true.into())).await;
        let client = Client::new(&base, "t".into(), dir.path().join("refused.jsonl"));
        let store = Store::open(&dir.path().join("other.db")).unwrap();
        let host = Host::new(
            Config {
                host: "h".into(),
                session: "s".into(),
                mux: fake.cfg.mux.clone(),
                replica: dir.path().join("other.db"),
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
            },
            client,
            store,
        );
        assert!(!host.publish(tell("FYI")).await);
        let stats = host.stats();
        assert_eq!(stats.write_failures, 1);
        assert_eq!(stats.recent[0].kind, "write");
        assert_eq!(stats.recent[0].subject, "msg.sent");
        let report = serde_json::to_string(&stats).unwrap();
        assert!(!report.contains("tightened"), "{report}");
    }

    /// #2898: a card in its Undo time is not withdrawn yet. That is no fault of the host, and the
    /// pass over ownerless trees raises no second card beside it and forgets no turn.
    #[tokio::test]
    async fn a_withdrawal_that_comes_too_early_is_later_and_no_fault() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("a").display().to_string();
        std::fs::create_dir_all(dir.path().join("a/.git")).unwrap();
        let posted = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = posted.clone();
        let app = axum::Router::new().route(
            "/events",
            axum::routing::post(async move |axum::Json(e): axum::Json<serde_json::Value>| {
                let kind = e["type"].as_str().unwrap_or_default().to_string();
                let early = kind == "ask.withdrawn";
                seen.lock().unwrap().push(kind);
                let (status, said) = match early {
                    true => (
                        409,
                        json!({"error": format!("c1 {}", crate::state::BEING_ANSWERED)}),
                    ),
                    false => (200, json!({"id": e["id"], "duplicate": false})),
                };
                let status = axum::http::StatusCode::from_u16(status).unwrap();
                (status, axum::Json(said))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let at = (dir.path(), url.as_str());
        let roomy = crate::sweep::roomy_fs;
        let (host, _herdr, _) = fake_host_at(at, "idle", "claude", ("> ", true), None, roomy).await;
        let faults = host.stats().write_failures;

        let event = |id: &str, kind: &str, data: serde_json::Value| {
            serde_json::from_value::<crate::event::Event>(json!({
                "id": id, "v": 1, "project": "p", "type": kind, "data": data,
                "actor": {"kind": "host", "id": "host:h"}, "ts": "2026-01-01T00:00:00Z",
            }))
            .unwrap()
        };
        let state = crate::state::State::fold(&[
            event(
                "t1",
                "worktree.state",
                json!({
                    "host": "h", "path": tree, "repo": "/co", "head": "a", "unpushed": 0,
                    "dirty": 0, "files": [], "last_commit": "2026-01-01T00:00:00Z",
                }),
            ),
            event(
                "c1",
                "ask.raised",
                json!({
                    "question": "Who owns these?\n1. /w/b | 1 MB", "cause": "ownerless@h",
                }),
            ),
        ]);
        let ledger = dir.path().join("ownerless.json");
        let card = json!({"trees": {&tree: {"stage": "card", "asked": true}}});
        std::fs::write(&ledger, card.to_string()).unwrap();
        crate::leftovers::serve(&host, &state, &mut Default::default()).await;

        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&ledger).unwrap()).unwrap();
        assert!(written["raised"].is_null(), "the turn is kept: {written}");
        assert_eq!(written["trees"][&tree]["stage"], "card");
        let posted = posted.lock().unwrap().clone();
        let asks: Vec<_> = posted.iter().filter(|k| k.starts_with("ask.")).collect();
        assert_eq!(asks, ["ask.withdrawn"], "no second card");
        assert_eq!(host.stats().write_failures, faults);

        // #3060: nobody is asked where nobody connected; while that cannot be read nothing of
        // the record is lost.
        for (list, stays) in [(Err("torn".into()), true), (Ok(vec![]), false)] {
            let _list = crate::connected::tests::pretend(list);
            crate::leftovers::serve(&host, &state, &mut Default::default()).await;
            let written: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&ledger).unwrap()).unwrap();
            assert_eq!(
                written["trees"][&tree]["stage"] == "card",
                stays,
                "{written}"
            );
        }
    }

    /// #1644: the entry the hub refuses spawns by stays listed among others, each try of the
    /// multiplexer putting it newest, and recovers.
    #[tokio::test]
    async fn the_unreached_multiplexer_keeps_its_place_in_a_full_list() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        host.mux_unreached("first.");
        for i in 0..KEEP - 1 {
            host.failed(Counted::Herdr, format!("pane {i}"), "x");
        }
        host.mux_unreached("again.");
        host.failed(Counted::Herdr, "one more", "x");
        let recent = host.stats().recent;
        let mine: Vec<_> = recent.iter().filter(|e| e.subject == MUX_SUBJECT).collect();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].text, format!("{NO_START}again."));
        host.recovered(Counted::Herdr, MUX_SUBJECT);
        let recent = host.stats().recent;
        assert!(
            recent
                .iter()
                .any(|e| e.subject == MUX_SUBJECT && e.recovered_at.is_some())
        );
    }

    #[tokio::test]
    async fn two_calls_for_one_agent_are_two_entries_and_one_answering_marks_only_itself() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        assert_eq!(host.subject_of("w:1"), "a");
        assert_eq!(host.subject_of("w:9"), "w:9");
        host.failed(Counted::Herdr, "a", "x");
        host.failed(Counted::Herdr, "a", "y");
        host.failed(Counted::Herdr, "a", "x");
        host.answered("a", "x");
        let got: Vec<_> = host.stats().recent;
        assert_eq!(got.len(), 2);
        assert_eq!((&*got[0].text, got[0].recovered_at), ("y", None));
        assert!(got[1].recovered_at.is_some());
    }

    #[tokio::test]
    async fn an_agent_that_left_its_pane_keeps_only_what_ended_well_and_lost_writes() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        host.failed(Counted::Herdr, "a", "answered");
        host.answered("a", "answered");
        host.failed(Counted::Herdr, "a", "x");
        host.failed(Counted::Ring, "a", "x");
        host.failed(Counted::Write, "a", "x");
        host.failed(Counted::Ring, "b", "x");
        host.agent_down("w:1", "pane closed").await;
        let got: Vec<_> = host.stats().recent;
        let left: Vec<_> = got.iter().map(|e| (&*e.kind, &*e.subject)).collect();
        assert_eq!(left, [("herdr", "a"), ("write", "a"), ("ring", "b")]);
        assert!(got[0].recovered_at.is_some());
    }

    #[tokio::test]
    async fn a_doorbell_that_fails_after_its_agent_left_is_counted_and_not_listed() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        *fake.refuse.lock().unwrap() = true;
        *fake.prompt_delay.lock().unwrap() = 500;
        let msg = tell("ASK").into_event();
        host.replica.lock().unwrap().append(&msg).unwrap();
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        until(|| !fake.prompts.lock().unwrap().is_empty()).await;
        host.ended(&host.agent_id("a"));
        until(|| host.stats().ring_failures > 0).await;
        assert_eq!(host.stats().recent, []);
    }
}
