//! The tells of an agent in a chat, the seated coordinator (#2227) or a taken chat (#2193):
//! one line for all that wait, sent only while the chat is proved idle, and `delivered` only
//! once the chat's own messages show it. While the coordinator works, its hooks read them
//! (`hook unread`); a taken chat has no hook, so they wait for it to rest.

use super::*;

/// One tell that waits for a chat.
pub(super) struct Due {
    pub id: String,
    pub msg: Msg,
    /// Its sender as the line names it.
    pub from: String,
    /// Its text with its files here.
    pub text: String,
    pub cycle: Option<u32>,
    pub key: Key,
}

/// The line for `due`: a single tell's own doorbell; more are named, not shown. `program` is
/// how the chat is to call the fleet. A chat with no hook to read its tells (`hooked`) is
/// told to read every one.
fn line(due: &[Due], program: &str, hooked: bool) -> String {
    if let [one] = due {
        let m = &one.msg;
        let bell = doorbell(
            &one.from,
            &m.to,
            &m.kind,
            &m.reference,
            &one.text,
            &one.id,
            !hooked || one.cycle.is_some(),
        );
        // Only the fleet's own end of the line, not the tell's words.
        return match bell.strip_suffix("; run agent-fleet read)") {
            Some(start) => format!("{start}; run {program} read)"),
            None => bell,
        };
    }
    let ids: Vec<&str> = due.iter().map(|d| d.id.as_str()).collect();
    format!(
        "[fleet host→{}] {} tells wait for you: run `{program} read`, never cut its output (ack {})",
        crate::host::short(&due[0].key.to),
        due.len(),
        ids.join(" ")
    )
}

/// How long a send to a chat may hold the typing lock.
const SEND: std::time::Duration = std::time::Duration::from_secs(10);

impl Host {
    pub(super) async fn ring_chat(
        &self,
        pane: &str,
        rings: &mut HashMap<String, Ring>,
        mut due: Vec<Due>,
        state: &State,
    ) {
        // Of the coordinator's chat `Mux::coordinator_away` says when it holds tells for long.
        let seat = pane == crate::mux::SEAT_PANE;
        let why = match self.cfg.mux.question(pane).await {
            Question::Clear => None,
            Question::Open => Some("its chat has an open question"),
            Question::Queued => Some("its chat holds a queued message, or does not show its queue"),
            Question::Unread => Some("its chat is not proved idle"),
        };
        // Its messages, read before anything is sent.
        let messages = match why {
            None if seat => crate::stuck::screen_of(self, pane).await,
            None => self.cfg.mux.chat_messages(pane).await,
            Some(_) => None,
        };
        let Some(messages) = messages else {
            let why = why.unwrap_or("its chat's messages cannot be read");
            for d in &due {
                if let Some(ring) = rings.get_mut(&d.id) {
                    ring.apply(&d.id, Move::Block);
                    ring.skip(&d.id, &d.key.to, why);
                    if !seat {
                        let (held, alerted) = (&mut ring.held, &mut ring.alerted);
                        self.held_alert(held, alerted, state, &d.key.to, &d.msg, why)
                            .await;
                    }
                }
            }
            return;
        };
        // The chat is clear: a later hold is told of from its own start.
        for d in &due {
            if let Some(ring) = rings.get_mut(&d.id) {
                (ring.held, ring.alerted) = (None, false);
            }
        }
        // A line whose send gave no clear answer, or that was rung before this host started,
        // may be there: then it is acknowledged, never sent twice.
        let mut left = Vec::new();
        for d in due.drain(..) {
            let Some(ring) = rings.get_mut(&d.id) else {
                continue;
            };
            let there = match &ring.sent {
                Some((line, before)) => crate::mux::times_shown(&messages, line) > *before,
                None => d.cycle.is_none() && has_id(&messages, &d.id),
            };
            if there && self.still(&d.key) {
                ring.sent = None;
                self.ack_seen(ring, &d.id, d.key.clone(), d.cycle, &d.msg.to)
                    .await;
            } else {
                left.push(d);
            }
        }
        left.retain(|d| self.still(&d.key));
        let Some(first) = left.first() else {
            return;
        };
        let to = first.key.to.clone();
        let text = line(&left, &self.cfg.mux.chat_command(), seat);
        // A restart would cut the send and its record apart.
        let Some(_busy) = self.ring_guard(format!("doorbell {}", first.id)) else {
            return;
        };
        // Looked at again under the lock, right before the send (#2714).
        let Some(mut typing) = self.typing_lock().await else {
            return;
        };
        if self.being_briefed(pane) || !matches!(self.cfg.mux.question(pane).await, Question::Clear)
        {
            return;
        }
        let before = crate::mux::times_shown(&messages, &text);
        for d in &left {
            if let Some(ring) = rings.get_mut(&d.id) {
                ring.tried = Some(Instant::now());
                ring.attempts += 1;
                ring.sent = Some((text.clone(), before));
            }
        }
        bump(&self.n.rings);
        let rung = chrono::Utc::now();
        let params = json!({ "target": pane, "text": text });
        let send = tokio::time::timeout(SEND, herdr_call(&self.cfg.mux, "agent.prompt", params));
        let sent = match typing.over(send).await {
            Ok(sent) => sent,
            // It may still land: the line is looked for before it is sent again.
            Err(e) => Err(e.into()),
        };
        drop(typing);
        if let Err(err) = sent {
            // `NotTaken` says nothing went out, so nothing is to be looked for.
            if err.downcast_ref::<NotTaken>().is_some() {
                for d in &left {
                    if let Some(ring) = rings.get_mut(&d.id) {
                        ring.sent = None;
                    }
                }
            }
            let what = "The line could not be sent into the agent's chat.";
            self.failed(Counted::Ring, crate::host::short(&to), what);
            eprintln!("agent-fleet host: {} to {to}: {err:#}", first.id);
            return;
        }
        self.recovered(Counted::Ring, crate::host::short(&to));
        for d in left {
            let Some(ring) = rings.get_mut(&d.id) else {
                continue;
            };
            ring.sent = None;
            let delivered = MsgDelivered {
                to: to.clone(),
                observed: AgentState::Working,
                rung: Some(rung),
                attempts: Some(ring.attempts),
                ack: true,
                session: None,
                // T3 Code puts its own notice before the line: the hook still prints the tell.
                taken: false,
            };
            let how = format!("{} to {} in its chat", how(d.cycle), d.msg.to);
            self.deliver(ring, &d.id, d.key, d.cycle, delivered, &how)
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::host::tests::{fake_host, tell, types, until};
    use std::os::unix::fs::PermissionsExt;

    const TO: &str = "agent:h/s/coordinator";

    /// What the stub's `t3_thread_list` and `t3_thread_read` say of the chat.
    type Says = Arc<Mutex<(Value, Value)>>;

    fn idle() -> (Value, Value) {
        (
            json!({"status": "completed", "waitingForInput": false}),
            json!({"status": "completed", "pendingRequestCount": 0}),
        )
    }

    /// A host with the coordinator seated in a chat of a stub T3 Code, whose messages are the
    /// lines `t3` (a script, run by its full path) was given; `then` ends the script.
    async fn seated(dir: &Path, says: (Value, Value), then: &str) -> (Arc<Host>, Says) {
        let says: Says = Arc::new(Mutex::new(says));
        let sent = dir.join("sent");
        let (now, lines) = (says.clone(), sent.clone());
        // While this file is there, the look before a send gives the taken chat back.
        let (give_back, taken) = (dir.join("give-back"), crate::mux::taken::path(dir));
        let fail_read = dir.join("fail-read");
        let (url, _) = crate::mux::serve(move |tool, args| {
            let (listed, mut read) = now.lock().unwrap().clone();
            let text = std::fs::read_to_string(&lines).unwrap_or_default();
            Some(match tool {
                // The stub's read carries what is queued; T3 Code says it here alone.
                "t3_queue" if read["no_queue"] == true => json!({}),
                "t3_queue" => {
                    json!({"items": read["queue"].as_array().cloned().unwrap_or_default()})
                }
                "t3_thread_list" => {
                    let mut t = listed;
                    t["threadId"] = "mcp:chat".into();
                    // As T3 Code: the chat is in its own project, listed only across all.
                    let threads = match args["allProjects"] == json!(true) {
                        true => vec![t],
                        false => vec![],
                    };
                    json!({"nextCursor": null, "threads": threads})
                }
                // One read of the thread fails.
                _ if std::fs::remove_file(&fail_read).is_ok() => return None,
                _ => {
                    if args["limit"] == json!(1) && give_back.exists() {
                        std::fs::write(&taken, r#"{"version":1,"chats":[]}"#).unwrap();
                    }
                    read["threadId"] = "mcp:chat".into();
                    let items: Vec<Value> = text
                        .lines()
                        .enumerate()
                        .map(|(i, l)| json!({"type": "user_message", "position": i, "text": l}))
                        .collect();
                    json!({"thread": read, "items": items, "nextCursor": null})
                }
            })
        })
        .await;
        std::fs::write(dir.join("tok"), "tok\n").unwrap();
        let seat = json!({"version": 1, "attempt": "a", "state": "seated", "session": "s",
            "program": "claude", "url": url, "token_file": dir.join("tok"),
            "thread": "mcp:chat"});
        std::fs::write(crate::seat::path(dir), seat.to_string()).unwrap();
        let t3 = dir.join("t3");
        // The line comes on stdin, `-` in its place: a command line is read by everyone.
        let script = format!(
            "#!/bin/sh\n[ \"$4\" = - ] || exit 9\n/bin/cat >> '{0}'\nprintf '\\n' >> '{0}'\n{then}\n",
            sent.display()
        );
        std::fs::write(&t3, script).unwrap();
        std::fs::set_permissions(&t3, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (host, _fake, _) = fake_host(dir, "idle", "claude", ("> ", true)).await;
        host.cfg.mux.give_t3(t3);
        host.inventory().await.unwrap();
        (host, says)
    }

    fn send_tells(host: &Host, kinds: &[&str]) {
        for kind in kinds {
            let mut e = tell(kind);
            let Known::MsgSent(m) = &mut e.body else {
                unreachable!()
            };
            m.to = TO.into();
            host.replica
                .lock()
                .unwrap()
                .append(&e.into_event())
                .unwrap();
        }
    }

    fn sent(dir: &Path) -> Vec<String> {
        let text = std::fs::read_to_string(dir.join("sent")).unwrap_or_default();
        text.lines().map(str::to_string).collect()
    }

    fn delivered(host: &Host) -> usize {
        types(host).iter().filter(|t| *t == "msg.delivered").count()
    }

    #[tokio::test]
    async fn all_waiting_tells_reach_an_idle_chat_as_one_line() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _) = seated(dir.path(), idle(), "").await;
        send_tells(&host, &["OK", "GO"]);
        let looping = tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| delivered(&host) == 2).await, "{:?}", types(&host));
        let lines = sent(dir.path());
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with("[fleet "), "{lines:?}");
        assert!(lines[0].contains("2 tells wait"), "{lines:?}");
        // The host's fleet has a name, and the line says it.
        assert!(
            lines[0].contains("`agent-fleet --instance i read`"),
            "{lines:?}"
        );
        looping.abort();
    }

    /// Lead's condition: a line could answer a question, so nothing is sent unless the chat is
    /// proved idle; a field T3 Code leaves out proves nothing.
    #[tokio::test]
    async fn nothing_is_sent_into_a_chat_that_is_not_proved_idle() {
        let dir = tempfile::tempdir().unwrap();
        let (listed, read) = idle();
        let not_idle = [
            (
                json!({"status": "completed", "waitingForInput": true}),
                read.clone(),
            ),
            (
                listed.clone(),
                json!({"status": "completed", "pendingRequestCount": 1}),
            ),
            (json!({"status": "completed"}), read.clone()),
            (listed.clone(), json!({"status": "completed"})),
            (
                json!({"status": "queued", "waitingForInput": false}),
                read.clone(),
            ),
            (
                listed.clone(),
                json!({"status": "running", "pendingRequestCount": 0}),
            ),
        ];
        let (host, says) = seated(dir.path(), not_idle[0].clone(), "").await;
        for case in not_idle {
            *says.lock().unwrap() = case.clone();
            let answer = host.cfg.mux.question(crate::mux::SEAT_PANE).await;
            assert_ne!(answer, Question::Clear, "{case:?}");
        }
        *says.lock().unwrap() = idle();
        assert_eq!(
            host.cfg.mux.question(crate::mux::SEAT_PANE).await,
            Question::Clear
        );
        *says.lock().unwrap() = (json!({"status": "completed"}), read);
        send_tells(&host, &["OK"]);
        let looping = tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!((sent(dir.path()).len(), delivered(&host)), (0, 0));
        looping.abort();
    }

    /// The seat's chat becomes the taken chat `mine`.
    fn take_the_seated_chat(dir: &Path) {
        let seat = std::fs::read_to_string(crate::seat::path(dir)).unwrap();
        let mut chat: Value = serde_json::from_str(&seat).unwrap();
        chat["name"] = "mine".into();
        std::fs::remove_file(crate::seat::path(dir)).unwrap();
        std::fs::write(
            crate::mux::taken::path(dir),
            json!({"version": 1, "chats": [chat]}).to_string(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn a_chat_given_back_between_the_look_and_the_send_gets_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _) = seated(dir.path(), idle(), "").await;
        take_the_seated_chat(dir.path());
        host.inventory().await.unwrap();
        std::fs::write(dir.path().join("give-back"), "").unwrap();
        let params = json!({"target": "t3chat-mine", "text": "x"});
        let err = herdr_call(&host.cfg.mux, "agent.prompt", params)
            .await
            .unwrap_err();
        assert!(err.downcast_ref::<NotTaken>().is_some(), "{err:#}");
        assert_eq!(sent(dir.path()).len(), 0);
    }

    /// A taken chat (#2193) is written to the same way, and held while it has a question.
    #[tokio::test]
    async fn a_tell_reaches_a_taken_chat_only_while_it_is_proved_idle() {
        const MINE: &str = "agent:h/s/mine";
        let dir = tempfile::tempdir().unwrap();
        let (listed, _) = idle();
        let open = (
            listed,
            json!({"status": "completed", "pendingRequestCount": 1}),
        );
        let (host, says) = seated(dir.path(), open, "").await;
        take_the_seated_chat(dir.path());
        host.inventory().await.unwrap();
        let mut e = tell("GO");
        let Known::MsgSent(m) = &mut e.body else {
            unreachable!()
        };
        m.to = MINE.into();
        host.replica
            .lock()
            .unwrap()
            .append(&e.into_event())
            .unwrap();
        let looping = tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!((sent(dir.path()).len(), delivered(&host)), (0, 0));
        *says.lock().unwrap() = idle();
        host.inventory().await.unwrap();
        host.wake.notify_one();
        assert!(until(|| delivered(&host) == 1).await, "{:?}", types(&host));
        let lines = sent(dir.path());
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].contains("agent-fleet --instance i read"),
            "{lines:?}"
        );
        looping.abort();
    }

    /// Before the claim the new chat is listed nowhere, so its request is said from the hook
    /// that ran in it, and at once.
    #[tokio::test]
    async fn a_new_chat_that_asks_before_its_claim_is_said() {
        let dir = tempfile::tempdir().unwrap();
        let (listed, _) = idle();
        let open = (
            listed,
            json!({"status": "running", "pendingRequestCount": 1}),
        );
        let (host, says) = seated(dir.path(), open, "").await;
        let file = crate::seat::path(dir.path());
        let seat = std::fs::read_to_string(&file).unwrap();
        let mut seat: Value = serde_json::from_str(&seat).unwrap();
        seat["state"] = "starting".into();
        seat["word"] = "w".into();
        seat.as_object_mut().unwrap().remove("thread");
        std::fs::write(&file, seat.to_string()).unwrap();
        host.inventory().await.unwrap();
        assert_eq!(host.cfg.mux.coordinator_away(), None, "no hook has run yet");
        std::fs::write(
            dir.path().join("coordinator-hook.json"),
            r#"{"attempt":"a","thread":"mcp:chat"}"#,
        )
        .unwrap();
        host.inventory().await.unwrap();
        assert_eq!(
            host.cfg.mux.coordinator_away(),
            Some(crate::mux::Away::NewChat)
        );
        // Refused: at rest, nothing open, no claim.
        *says.lock().unwrap() = idle();
        host.inventory().await.unwrap();
        assert_eq!(
            host.cfg.mux.coordinator_away(),
            Some(crate::mux::Away::NewRefused)
        );
        // `go on`: it asks again.
        let (listed, _) = idle();
        *says.lock().unwrap() = (
            listed,
            json!({"status": "running", "pendingRequestCount": 1}),
        );
        host.inventory().await.unwrap();
        assert_eq!(
            host.cfg.mux.coordinator_away(),
            Some(crate::mux::Away::NewChat)
        );
        // Its turn failed before anything ran: no hook, only the host's note of the launch.
        std::fs::remove_file(dir.path().join("coordinator-hook.json")).unwrap();
        crate::seat::launched(dir.path(), "a", "mcp:chat").unwrap();
        let (listed, mut read) = idle();
        read["thread"]["status"] = "failed".into();
        *says.lock().unwrap() = (listed, read);
        host.inventory().await.unwrap();
        assert_eq!(
            host.cfg.mux.coordinator_away(),
            Some(crate::mux::Away::NewRefused)
        );
        // It claimed: at rest until the host seats it, and nothing was refused.
        std::fs::write(
            dir.path().join("coordinator-claim.json"),
            r#"{"attempt":"a","thread":"mcp:chat"}"#,
        )
        .unwrap();
        *says.lock().unwrap() = idle();
        host.inventory().await.unwrap();
        assert_eq!(host.cfg.mux.coordinator_away(), None);
    }

    /// #2828: launched, and T3 Code has begun no run of it: slow, and nothing was refused.
    #[tokio::test]
    async fn a_new_chat_whose_first_turn_begins_late_is_not_called_refused() {
        let dir = tempfile::tempdir().unwrap();
        let says_of = |status: &str| {
            (
                json!({"status": status, "waitingForInput": false}),
                json!({"status": status, "pendingRequestCount": 0}),
            )
        };
        let (host, says) = seated(dir.path(), says_of("idle"), "").await;
        let file = crate::seat::path(dir.path());
        let mut seat: Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        seat["state"] = "starting".into();
        seat["word"] = "w".into();
        seat.as_object_mut().unwrap().remove("thread");
        std::fs::write(&file, seat.to_string()).unwrap();
        crate::seat::launched(dir.path(), "a", "mcp:chat").unwrap();
        // A read that failed says nothing: not that it began, and so not that it stopped.
        std::fs::write(dir.path().join("fail-read"), "").unwrap();
        host.inventory().await.unwrap();
        assert!(!dir.path().join("fail-read").exists(), "the read was made");
        assert_eq!(host.cfg.mux.coordinator_away(), None, "one read failed");
        host.say_held_up();
        for (status, away) in [
            ("idle", None),
            ("queued", None),
            ("running", None),
            ("interrupted", Some(crate::mux::Away::NewRefused)),
        ] {
            *says.lock().unwrap() = says_of(status);
            host.inventory().await.unwrap();
            assert_eq!(host.cfg.mux.coordinator_away(), away, "{status}");
            host.say_held_up();
            host.say_held_up();
        }
        // Each once, for the command that waits: it goes on at the first, and ends at the other.
        let log = crate::seat_move::said(dir.path());
        let want = [crate::seat_move::NOT_BEGUN, crate::state::AWAY_NEW_REFUSED];
        assert_eq!(log.lines().collect::<Vec<_>>(), want);
    }

    /// T3 Code keeps a line it queued through a restart of the app and runs it with the next
    /// send: while it is queued nothing is sent, and once it runs it is not sent again.
    #[tokio::test]
    async fn a_line_t3_code_holds_queued_is_not_sent_again() {
        let dir = tempfile::tempdir().unwrap();
        let rest = json!({"status": "cancelled", "waitingForInput": false});
        let read = json!({"status": "cancelled", "pendingRequestCount": 0,
            "queue": [{"text": "x"}],
            "recentRuns": [{"ordinal": 8, "status": "cancelled"}]});
        let (host, says) = seated(dir.path(), (rest, read), "").await;
        send_tells(&host, &["OK"]);
        let id = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .pop()
            .unwrap()
            .id;
        let looping = tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!((sent(dir.path()).len(), delivered(&host)), (0, 0));
        // T3 Code ran it: the chat's messages show the line.
        std::fs::write(dir.path().join("sent"), format!("[fleet x] y (ack {id})\n")).unwrap();
        *says.lock().unwrap() = idle();
        tokio::time::sleep(Duration::from_millis(1100)).await;
        host.inventory().await.unwrap();
        host.wake.notify_one();
        assert!(until(|| delivered(&host) == 1).await, "{:?}", types(&host));
        assert_eq!(sent(dir.path()).len(), 1);
        looping.abort();
    }

    /// The warning of a queued message ends when the person sends it or the chat is at work,
    /// also with no tell due, so that nothing asks whether the chat takes a line.
    #[tokio::test]
    async fn what_is_said_of_a_queued_message_ends_without_a_tell_that_is_due() {
        let dir = tempfile::tempdir().unwrap();
        let queued = |status: &str| {
            (
                json!({"status": status, "waitingForInput": false}),
                json!({"status": status, "pendingRequestCount": 0,
                    "queue": [{"text": "x"}]}),
            )
        };
        let (host, says) = seated(dir.path(), queued("cancelled"), "").await;
        host.cfg.mux.set_away_after(Duration::ZERO);
        for after in [idle(), queued("running")] {
            *says.lock().unwrap() = queued("cancelled");
            host.cfg.mux.question(crate::mux::SEAT_PANE).await;
            host.inventory().await.unwrap();
            assert_eq!(
                host.cfg.mux.coordinator_away(),
                Some(crate::mux::Away::Queued)
            );
            *says.lock().unwrap() = after;
            host.inventory().await.unwrap();
            assert_eq!(host.cfg.mux.coordinator_away(), None);
        }
    }

    /// A T3 Code that shows no queue gets no tell, and that is said.
    #[tokio::test]
    async fn a_chat_whose_queue_cannot_be_read_gets_nothing_and_it_is_said() {
        let dir = tempfile::tempdir().unwrap();
        let (listed, mut read) = idle();
        read["no_queue"] = true.into();
        let (host, _) = seated(dir.path(), (listed, read), "").await;
        host.cfg.mux.set_away_after(Duration::ZERO);
        send_tells(&host, &["OK"]);
        let looping = tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!((sent(dir.path()).len(), delivered(&host)), (0, 0));
        assert_eq!(
            host.cfg.mux.coordinator_away(),
            Some(crate::mux::Away::Queued)
        );
        looping.abort();
    }

    /// A send that ends in an error may have arrived: the chat's messages say, before anything
    /// is sent again.
    #[tokio::test]
    async fn a_line_that_arrived_despite_an_error_is_not_sent_twice() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _) = seated(dir.path(), idle(), "exit 1").await;
        send_tells(&host, &["OK"]);
        let looping = tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| sent(dir.path()).len() == 1).await);
        tokio::time::sleep(Duration::from_millis(1200)).await;
        host.wake.notify_one();
        assert!(until(|| delivered(&host) == 1).await, "{:?}", types(&host));
        assert_eq!(sent(dir.path()).len(), 1);
        looping.abort();
    }

    /// A question that stays open holds up every tell, so it is said, and taken back.
    #[tokio::test]
    async fn a_question_open_for_long_is_said_and_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        let (listed, _) = idle();
        let open = (
            listed,
            json!({"status": "running", "pendingRequestCount": 1}),
        );
        let (host, says) = seated(dir.path(), open, "").await;
        host.inventory().await.unwrap();
        assert_eq!(host.cfg.mux.coordinator_away(), None);
        host.cfg.mux.set_away_after(Duration::ZERO);
        host.inventory().await.unwrap();
        assert_eq!(
            host.cfg.mux.coordinator_away(),
            Some(crate::mux::Away::Question)
        );
        *says.lock().unwrap() = idle();
        host.inventory().await.unwrap();
        assert_eq!(host.cfg.mux.coordinator_away(), None);
    }

    /// Moved back, nothing more is said of the chat.
    #[tokio::test]
    async fn what_is_said_of_the_chat_ends_when_the_coordinator_leaves_it() {
        let dir = tempfile::tempdir().unwrap();
        let (listed, _) = idle();
        let open = (
            listed,
            json!({"status": "running", "pendingRequestCount": 1}),
        );
        let (host, _) = seated(dir.path(), open, "").await;
        host.cfg.mux.set_away_after(Duration::ZERO);
        host.inventory().await.unwrap();
        assert_eq!(
            host.cfg.mux.coordinator_away(),
            Some(crate::mux::Away::Question)
        );
        let file = crate::seat::path(dir.path());
        let seat = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, seat.replace("seated", "returning")).unwrap();
        host.inventory().await.unwrap();
        assert_eq!(host.cfg.mux.coordinator_away(), None);
    }
}
