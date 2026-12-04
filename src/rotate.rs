//! `coordinator rotate`: the root coordinator hands its role to a fresh session in the same pane
//! under the same name. The hub keys the role and the unread tells by that name, so both carry
//! over; what the old session knew travels in the handover file.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use serde_json::json;

use crate::host::herdr_call;
use crate::state::State;

/// The handover the running coordinator writes before `coordinator rotate`, in the config dir.
pub const HANDOVER: &str = "coordinator-handover.md";
/// A handover older than this is a previous rotation's, not this one's.
const FRESH: Duration = Duration::from_secs(30 * 60);

pub fn handover_path(cfg_dir: &Path) -> PathBuf {
    cfg_dir.join(HANDOVER)
}

/// The handover for this rotation: present, not blank, written in the last 30 minutes.
pub fn read_handover(cfg_dir: &Path, now: SystemTime) -> Result<String> {
    let p = handover_path(cfg_dir);
    let what = "open asks, in-flight work, decisions pending, standing leads";
    let text = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            bail!("write the handover first ({what}) to {}", p.display())
        }
        Err(e) => return Err(e).with_context(|| format!("read {}", p.display())),
    };
    if text.trim().is_empty() {
        bail!("{} is empty: write the handover ({what})", p.display());
    }
    let written = std::fs::metadata(&p)?.modified()?;
    if now.duration_since(written).unwrap_or_default() > FRESH {
        bail!(
            "{} is over 30 minutes old: write this rotation's handover ({what})",
            p.display()
        );
    }
    Ok(text)
}

/// Only the agent that holds the root-coordinator role rotates it.
pub fn refuse_unless_coordinator(s: &State, me: &str) -> Result<()> {
    match s.coordinator() {
        Some(holder) if holder == me => Ok(()),
        Some(holder) => bail!("{holder} holds the coordinator role, not {me}"),
        None => bail!(
            "nobody holds the coordinator role: no agent that is up declared root-coordinator"
        ),
    }
}

/// The new session's system prompt: the coordinator prompt, then the old session's handover.
pub fn rotated_prompt(prompt: &str, handover: &str) -> String {
    format!("{prompt}\n\n## Handover from the previous coordinator session\n\n{handover}")
}

/// The new session's first message.
pub const ROTATED_OPENING: &str = "You are a fresh session of the root coordinator, rotated in by `agent-fleet coordinator rotate`. Read the handover at the end of your system prompt, run `agent-fleet role me root-coordinator` and `agent-fleet read`, then start your next tick.";

/// The detached second half, once `rotate` has returned: wait until the old session in `pane`
/// ends its turn, ask it to `/exit`, wait for the pane's shell, run `start` there, then set the
/// handover aside so the next rotation needs a new one.
pub async fn finish(sock: &Path, pane: &str, start: &[String], handover: &Path) -> Result<()> {
    finish_within(sock, pane, start, handover, EXIT_WAIT).await
}

/// How long the old session has to leave the pane after `/exit`.
const EXIT_WAIT: Duration = Duration::from_secs(60);

async fn finish_within(
    sock: &Path,
    pane: &str,
    start: &[String],
    handover: &Path,
    exit_wait: Duration,
) -> Result<()> {
    let until = json!(["idle", "done"]);
    herdr_call(
        sock,
        "agent.wait",
        json!({ "target": pane, "until": until, "timeout_ms": 600_000 }),
    )
    .await
    .context("the old session never ended its turn")?;
    herdr_call(
        sock,
        "agent.prompt",
        json!({ "target": pane, "text": "/exit" }),
    )
    .await
    .context("ask the old session to /exit")?;
    let deadline = tokio::time::Instant::now() + exit_wait;
    loop {
        let got = herdr_call(sock, "agent.get", json!({ "target": pane })).await?;
        if got["agent"]["agent"].is_null() {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            bail!("the old session in {pane} did not leave after /exit; no new session started");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let status = tokio::process::Command::new(&start[0])
        .args(&start[1..])
        .status()
        .await
        .with_context(|| format!("run {}", start[0]))?;
    if !status.success() {
        bail!("{} exited {status}; the pane is at its shell", start[0]);
    }
    let used = handover.with_extension("md.used");
    std::fs::rename(handover, &used)
        .with_context(|| format!("set {} aside", handover.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    #[test]
    fn the_handover_must_exist_be_written_and_be_fresh() {
        let d = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let err = read_handover(d.path(), now).unwrap_err().to_string();
        assert!(err.contains(HANDOVER), "names the file to write: {err}");
        std::fs::write(handover_path(d.path()), " \n").unwrap();
        assert!(read_handover(d.path(), now).is_err(), "a blank one is none");
        std::fs::write(handover_path(d.path()), "open asks: none").unwrap();
        assert_eq!(read_handover(d.path(), now).unwrap(), "open asks: none");
        let later = now + Duration::from_secs(31 * 60);
        let err = read_handover(d.path(), later).unwrap_err().to_string();
        assert!(err.contains("old"), "a stale one is refused: {err}");
    }

    #[test]
    fn only_the_role_holder_rotates() {
        let id = |n: &str| format!("agent:h/s/{n}");
        let ev = |body| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: id("x"),
                },
                "p",
                body,
            )
            .into_event()
        };
        let mut s = State::default();
        assert!(refuse_unless_coordinator(&s, &id("coordinator")).is_err());
        for n in ["coordinator", "lead"] {
            s.apply(&ev(Known::AgentUp(AgentUp {
                agent: id(n),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: None,
            })));
        }
        s.apply(&ev(Known::AgentRole(AgentRole {
            agent: id("coordinator"),
            level: Some(Level::RootCoordinator),
            lead: None,
            domain: None,
        })));
        assert!(refuse_unless_coordinator(&s, &id("coordinator")).is_ok());
        let err = refuse_unless_coordinator(&s, &id("lead"))
            .unwrap_err()
            .to_string();
        assert!(err.contains(&id("coordinator")), "names the holder: {err}");
    }

    #[test]
    fn the_rotated_prompt_is_the_coordinator_prompt_then_the_handover() {
        let p = rotated_prompt("RULES", "asks: none\n");
        assert!(p.starts_with("RULES"));
        let (rules, rest) = (p.find("RULES").unwrap(), p.find("asks: none").unwrap());
        assert!(rules < rest);
        assert!(p.contains("Handover"), "{p}");
    }

    /// A herdr stand-in for one pane: the old session is `working` until the test lets it rest,
    /// and leaves the pane when it gets `/exit`.
    #[derive(Default)]
    struct Pane {
        calls: Mutex<Vec<String>>,
        prompts: Mutex<Vec<String>>,
        gone: Mutex<bool>,
        /// The old session ignores `/exit`.
        stubborn: bool,
    }

    async fn serve(fake: Arc<Pane>, listener: UnixListener) {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            let fake = fake.clone();
            tokio::spawn(async move {
                let (rd, mut wr) = s.into_split();
                let Ok(Some(line)) = BufReader::new(rd).lines().next_line().await else {
                    return;
                };
                let req: serde_json::Value = serde_json::from_str(&line).unwrap();
                let method = req["method"].as_str().unwrap().to_string();
                fake.calls.lock().unwrap().push(method.clone());
                let result = match method.as_str() {
                    "agent.wait" => json!({ "agent": { "agent_status": "idle" } }),
                    "agent.prompt" => {
                        let text = req["params"]["text"].as_str().unwrap().to_string();
                        if text == "/exit" && !fake.stubborn {
                            *fake.gone.lock().unwrap() = true;
                        }
                        fake.prompts.lock().unwrap().push(text);
                        json!({ "agent": { "agent_status": "working" } })
                    }
                    "agent.get" => {
                        let agent = if *fake.gone.lock().unwrap() {
                            json!(null)
                        } else {
                            json!("claude")
                        };
                        json!({ "agent": { "agent": agent, "pane_id": "w:1" } })
                    }
                    m => panic!("unexpected herdr call {m}"),
                };
                let reply = json!({ "id": "fleet", "result": result });
                wr.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
            });
        }
    }

    #[tokio::test]
    async fn finish_waits_for_the_turn_exits_the_old_session_then_starts_the_new_one() {
        let d = tempfile::tempdir().unwrap();
        let sock = d.path().join("herdr.sock");
        let fake = Arc::new(Pane::default());
        tokio::spawn(serve(fake.clone(), UnixListener::bind(&sock).unwrap()));
        let handover = handover_path(d.path());
        std::fs::write(&handover, "asks: none").unwrap();
        let started = d.path().join("started");
        let start: Vec<String> = ["sh", "-c", &format!("echo up > '{}'", started.display())]
            .map(String::from)
            .into();

        finish(&sock, "w:1", &start, &handover).await.unwrap();

        let calls = fake.calls.lock().unwrap().clone();
        assert_eq!(calls[..2], ["agent.wait", "agent.prompt"], "{calls:?}");
        assert_eq!(*fake.prompts.lock().unwrap(), ["/exit"]);
        assert_eq!(calls.last().unwrap(), "agent.get", "{calls:?}");
        assert!(started.exists(), "the new session was started");
        assert!(!handover.exists(), "the handover is set aside once used");
    }

    #[tokio::test]
    async fn finish_never_starts_a_second_session_beside_one_that_did_not_leave() {
        let d = tempfile::tempdir().unwrap();
        let sock = d.path().join("herdr.sock");
        let fake = Arc::new(Pane {
            stubborn: true,
            ..Pane::default()
        });
        tokio::spawn(serve(fake.clone(), UnixListener::bind(&sock).unwrap()));
        let handover = handover_path(d.path());
        std::fs::write(&handover, "asks: none").unwrap();
        let started = d.path().join("started");
        let start: Vec<String> = ["sh", "-c", &format!("echo up > '{}'", started.display())]
            .map(String::from)
            .into();
        let err = finish_within(&sock, "w:1", &start, &handover, Duration::from_millis(300))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("/exit"), "{err}");
        assert!(!started.exists());
        assert!(handover.exists(), "kept for a retry");
    }
}
