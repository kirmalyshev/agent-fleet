//! Events the hub has and this host's log holds as refused (#2974). An event with an id made from
//! what it is about is written again after a refusal, and the hub may take it then. Its feed
//! brings it (`Host::take_back`); one it took before this host knew how is looked for.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use anyhow::Result;

use super::Host;
use crate::client::Found;
use crate::event::{ActorKind, Body, Event, Known};
use crate::state::{DEADLETTER, State, TELL_DIGEST, UNREAD};

/// The `meta` key of the letters that came back and ring for nothing: a JSON list of ids.
const MUTED: &str = "late_muted";

/// The most pages (1000 events each) one look reads.
const PAGES: usize = 200;

const AGAIN_MIN: Duration = Duration::from_secs(60);
const AGAIN_MAX: Duration = Duration::from_secs(60 * 60);

/// A look for one event. A start of the host forgets it: the next duplicate starts one more, of
/// at most `PAGES` reads.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Look {
    /// Asked at `at`; `failed` looks got no answer.
    Due {
        ty: &'static str,
        /// The event in the hub's log it stands after.
        start: String,
        at: Instant,
        failed: u32,
    },
    /// The hub's log was read and it is not there.
    NotFound,
}

/// How long after the `failed`th look without an answer the next one is.
fn again_after(failed: u32) -> Duration {
    AGAIN_MIN
        .saturating_mul(1 << failed.saturating_sub(1).min(10))
        .min(AGAIN_MAX)
}

/// The tells the letter `e` stands for; `None` when it is no letter of a host about tells.
fn letter_of(e: &Event) -> Option<Vec<&String>> {
    let Body::Known(Known::MsgSent(m)) = &e.body else {
        return None;
    };
    (e.actor.kind == ActorKind::Host
        && [DEADLETTER, TELL_DIGEST, UNREAD].contains(&m.kind.as_str()))
    .then(|| e.re.iter().chain(&m.closes).collect())
}

/// Whether the letter `e`, back late, rings for nothing.
fn rings_for_nothing(state: &State, e: &Event) -> bool {
    letter_of(e).is_some_and(|tells| !tells.iter().any(|id| state.rings_late(id)))
}

impl Host {
    /// The hub answered that it has `e`: where the row here is a refused one, it is looked for.
    pub(super) fn look_for(&self, e: &Event) {
        let start = {
            let replica = self.replica.lock().unwrap();
            if !replica.is_refused(&e.id).unwrap_or(false) {
                return;
            }
            let closes = match &e.body {
                Body::Known(Known::MsgSent(m)) => m.closes.as_slice(),
                _ => &[],
            };
            // By place, not by id: a tell that waited in a spool has an id older than its place.
            e.re.iter()
                .chain(closes)
                .filter_map(|id| Some((replica.seq_of(id).ok()??, id)))
                .min()
                .map(|(_, id)| id.clone())
        };
        let (Some(start), Body::Known(known)) = (start, &e.body) else {
            return;
        };
        let due = Look::Due {
            ty: known.type_name(),
            start,
            at: Instant::now(),
            failed: 0,
        };
        let mut looks = self.looks.lock().unwrap();
        looks.entry(e.id.clone()).or_insert(due);
    }

    pub(super) async fn late_loop(self: std::sync::Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            self.look(Instant::now()).await;
        }
    }

    /// One look for each event that is due at `now`.
    async fn look(&self, now: Instant) {
        let looks = self.looks.lock().unwrap().clone();
        for (id, look) in looks {
            let Look::Due {
                ty,
                start,
                at,
                failed,
            } = look
            else {
                continue;
            };
            if at > now {
                continue;
            }
            let found = self.client.find_event(&id, ty, &start, PAGES).await;
            let next = match found.and_then(|f| match f {
                Found::Event(e) => self.take_back(&e).map(|()| None),
                Found::Not => Ok(Some(Look::NotFound)),
            }) {
                Ok(None) => None,
                Ok(Some(over)) => {
                    eprintln!(
                        "agent-fleet host: {id}: the hub says it has it, and its log after {start} does not show it"
                    );
                    Some(over)
                }
                Err(err) => {
                    let failed = failed + 1;
                    let wait = again_after(failed);
                    eprintln!(
                        "agent-fleet host: {id}: not read from the hub ({}); again in {} s",
                        crate::cmdline::without_quoted(&format!("{err:#}")),
                        wait.as_secs()
                    );
                    Some(Look::Due {
                        ty,
                        start,
                        at: now + wait,
                        failed,
                    })
                }
            };
            let mut looks = self.looks.lock().unwrap();
            match next {
                Some(next) => looks.insert(id, next),
                None => looks.remove(&id),
            };
        }
    }

    /// Takes `e`, which came from the hub's log, in the place of the refused row with its id.
    pub(super) fn take_back(&self, e: &Event) -> Result<()> {
        // Judged before it is folded: that takes the tells off their recipients' queues.
        let view = self.view()?;
        let muted = rings_for_nothing(&view.state, e);
        {
            let replica = self.replica.lock().unwrap();
            if !replica.is_refused(&e.id)? {
                return Ok(());
            }
            if muted {
                let mut ids = read_muted(&replica);
                ids.retain(|id| view.state.mail.contains_key(id));
                ids.insert(e.id.clone());
                replica.set_meta(MUTED, &serde_json::to_string(&ids)?)?;
                *self.late_muted.lock().unwrap() = ids;
            }
            if let Some(same) = replica.replace_refused(e)? {
                let id = &e.id;
                let other = if same { "" } else { ", with other content" };
                eprintln!("agent-fleet host: {id}: refused before, the hub has it now{other}");
            }
        }
        self.wake.notify_one();
        Ok(())
    }

    /// Whether the letter `id` came back late and rings for nothing.
    pub(super) fn late_muted(&self, id: &str) -> bool {
        self.late_muted.lock().unwrap().contains(id)
    }
}

pub(super) fn read_muted(replica: &crate::store::Store) -> BTreeSet<String> {
    let kept = replica.meta(MUTED).ok().flatten().unwrap_or_default();
    serde_json::from_str(&kept).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use super::*;
    use crate::event::{AgentState, AgentUp, Envelope, MsgSent};
    use crate::host::tests::{fake_host, fake_host_with_hub};
    use crate::store::{Standing, Store};

    fn up(host: &Host, name: &str) -> Envelope<Known> {
        host.presence(Known::AgentUp(AgentUp {
            agent: format!("agent:h/s/{name}"),
            host: "h".into(),
            kind: Some("claude".into()),
            state: AgentState::Working,
            pane: Some(format!("w:{name}")),
        }))
    }

    fn to_late(host: &Host, kind: &str, re: &str) -> Envelope<Known> {
        host.presence(Known::MsgSent(MsgSent {
            answer_by: None,
            to: "agent:h/s/late".into(),
            kind: kind.into(),
            reference: "r".into(),
            text: "first".into(),
            closes: Vec::new(),
            group: None,
        }))
        .re(re)
    }

    async fn feed(host: &Host, after: Option<&str>) -> Vec<Event> {
        host.client.events_after(after).await.unwrap()
    }

    fn standing_refused(host: &Host, id: &str) -> bool {
        host.replica.lock().unwrap().is_refused(id).unwrap()
    }

    fn times(host: &Host, id: &str) -> usize {
        let log = host.replica.lock().unwrap().all().unwrap();
        log.iter().filter(|e| e.id == id).count()
    }

    /// A letter written with the hub away and refused at the replay, as the hub does it to one
    /// for an agent it never saw; then that agent comes up. Gives the letter and what it is about.
    async fn refused_at_the_replay(host: &Host, dir: &Path) -> (Envelope<Known>, String) {
        let first = up(host, "first");
        assert!(host.publish(first.clone()).await);
        let letter = to_late(host, "FYI", &first.id);
        let e = letter.clone().into_event();
        assert!(host.replica.lock().unwrap().append_local(&e).unwrap());
        let line = serde_json::to_string(&e).unwrap();
        std::fs::write(dir.join("spool.jsonl"), line + "\n").unwrap();
        assert!(host.view().unwrap().state.mail.contains_key(&e.id));
        assert_eq!(host.client.flush_spool().await.unwrap().rejected, 1);
        assert!(!host.view().unwrap().state.mail.contains_key(&e.id));
        assert!(standing_refused(host, &e.id));
        assert!(host.publish(up(host, "late")).await);
        (letter, first.id)
    }

    /// #2974, the replay: refused, then accepted by the hub, then folded, once.
    #[tokio::test]
    async fn an_event_the_hub_takes_after_a_refusal_is_folded_when_its_feed_brings_it() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake) = fake_host_with_hub(dir.path()).await;
        let (letter, _) = refused_at_the_replay(&host, dir.path()).await;
        let mut again = letter.clone();
        let Known::MsgSent(m) = &mut again.body else {
            unreachable!()
        };
        m.text = "second".into();
        assert!(host.publish(again).await);
        assert!(standing_refused(&host, &letter.id), "not by its own write");
        assert!(!host.view().unwrap().state.mail.contains_key(&letter.id));
        for _ in 0..2 {
            let page = feed(&host, None).await;
            let last = page.last().unwrap().id.clone();
            host.ingest(&page, Some(&last)).unwrap();
            // Reads the old verdict again too.
            let view = host.view().unwrap();
            assert_eq!(view.state.mail[&letter.id].msg.text, "second", "the hub's");
        }
        assert_eq!(times(&host, &letter.id), 1);
        drop(host);
        let log = Store::open(&dir.path().join("replica.db")).unwrap();
        assert!(log.all().unwrap().iter().any(|e| e.id == letter.id));
    }

    /// The feed is past it: the hub's answer `duplicate` starts one look.
    #[tokio::test]
    async fn an_event_the_feed_brought_before_is_looked_for() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake) = fake_host_with_hub(dir.path()).await;
        let (letter, about) = refused_at_the_replay(&host, dir.path()).await;
        assert!(host.publish(letter.clone()).await);
        assert!(host.looks.lock().unwrap().is_empty(), "the feed brings it");
        assert!(host.publish(letter.clone()).await);
        let look = host.looks.lock().unwrap().get(&letter.id).cloned();
        assert!(matches!(look, Some(Look::Due { start, .. }) if start == about));
        host.look(Instant::now()).await;
        assert!(host.view().unwrap().state.mail.contains_key(&letter.id));
        assert!(host.looks.lock().unwrap().is_empty());
        assert!(host.publish(letter.clone()).await);
        assert!(host.looks.lock().unwrap().is_empty(), "not refused anymore");
    }

    fn due(host: &Host, id: &str, start: &str, at: Instant) {
        let look = Look::Due {
            ty: "msg.sent",
            start: start.into(),
            at,
            failed: 0,
        };
        host.looks.lock().unwrap().insert(id.into(), look);
    }

    #[tokio::test]
    async fn an_event_not_in_the_hubs_log_is_looked_for_once() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake) = fake_host_with_hub(dir.path()).await;
        let (letter, about) = refused_at_the_replay(&host, dir.path()).await;
        for start in [about.as_str(), "01J00000000000000000000000"] {
            due(&host, &letter.id, start, Instant::now());
            host.look(Instant::now()).await;
            host.look_for(&letter.clone().into_event());
            assert_eq!(host.looks.lock().unwrap()[&letter.id], Look::NotFound);
        }
        assert!(standing_refused(&host, &letter.id));
    }

    /// No answer is not "not found": asked again, at growing distances.
    #[tokio::test]
    async fn a_hub_that_does_not_answer_is_asked_again_later() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let mut now = Instant::now();
        due(&host, "x", "s", now);
        for (n, wait) in [(1, 60), (2, 120), (3, 240)] {
            for _ in 0..2 {
                host.look(now).await;
                let look = host.looks.lock().unwrap()["x"].clone();
                let Look::Due { at, failed, .. } = look else {
                    panic!("{look:?}");
                };
                assert_eq!((failed, at), (n, now + Duration::from_secs(wait)));
            }
            now += Duration::from_secs(wait);
        }
        assert_eq!(again_after(7), AGAIN_MAX);
        assert_eq!(again_after(u32::MAX), AGAIN_MAX);
    }

    /// What a letter seven days old still rings for.
    #[tokio::test]
    async fn a_late_letter_rings_only_for_a_tell_that_still_waits() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let old = chrono::Utc::now() - chrono::Duration::days(7);
        let agent = |id: &str, body: Known| {
            let mut e = host.presence(body);
            e.actor.kind = ActorKind::Agent;
            e.actor.id = id.into();
            e
        };
        let sent = |from: &str, to: &str, kind: &str| {
            let body = Known::MsgSent(MsgSent {
                answer_by: None,
                to: to.into(),
                kind: kind.into(),
                reference: "r".into(),
                text: "x".into(),
                closes: Vec::new(),
                group: None,
            });
            agent(from, body).into_event()
        };
        let mut s = State::default();
        for name in ["lead", "a"] {
            s.apply(&up(&host, name).into_event());
        }
        let (lead, a) = ("agent:h/s/lead", "agent:h/s/a");
        let tell = |s: &mut State, from: &str, kind: &str| {
            let mut e = sent(from, lead, kind);
            e.ts = old;
            s.apply(&e);
            e.id
        };
        let waits = tell(&mut s, a, "REVIEW");
        let read = tell(&mut s, a, "REVIEW");
        let gone = tell(&mut s, "agent:h/s/ghost", "REVIEW");
        let brake = tell(&mut s, "agent:h/s/ghost", "STOP");
        let asked = tell(&mut s, a, "QUESTION");
        s.apply(
            &agent(lead, Known::MsgRead(crate::event::MsgRead {}))
                .re(&read)
                .into_event(),
        );
        let letter = |ids: &[&String]| {
            let mut e = to_late(&host, DEADLETTER, ids[0]);
            if let Known::MsgSent(m) = &mut e.body {
                m.closes = ids[1..].iter().map(|id| id.to_string()).collect();
            }
            e.into_event()
        };
        assert!(!rings_for_nothing(&s, &letter(&[&waits])));
        assert!(!rings_for_nothing(&s, &letter(&[&asked])), "no answer yet");
        assert!(!rings_for_nothing(&s, &letter(&[&brake])));
        assert!(rings_for_nothing(&s, &letter(&[&read])));
        assert!(rings_for_nothing(&s, &letter(&[&gone])));
        assert!(rings_for_nothing(&s, &letter(&[&"pruned".to_string()])));
        assert!(!rings_for_nothing(&s, &letter(&[&read, &gone, &waits])));
        s.apply(&sent(lead, a, "ANSWER"));
        assert!(rings_for_nothing(&s, &letter(&[&asked])), "answered");
        let other = to_late(&host, "STILL-WAITING", &read).into_event();
        assert!(!rings_for_nothing(&s, &other), "no letter about a tell");
    }

    /// The mute is kept over a start of the host.
    #[tokio::test]
    async fn a_muted_letter_stays_muted_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let e = to_late(&host, DEADLETTER, "pruned").into_event();
        {
            let log = host.replica.lock().unwrap();
            log.append_local(&e).unwrap();
            let refused = Standing::Refused {
                status: 409,
                why: "test".into(),
            };
            assert!(log.advance(&e.id, refused).unwrap());
        }
        host.take_back(&e).unwrap();
        assert!(host.late_muted(&e.id));
        let host: Arc<Host> = host;
        assert!(read_muted(&host.replica.lock().unwrap()).contains(&e.id));
    }
}
