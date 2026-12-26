//! The host's side of a coordinator's move (#2227): it reads the facts `crate::seat_move` wants
//! and does the step that is due. It is the only writer of the seat after the person's yes,
//! and each write names the move's attempt, so a late step of an earlier move is refused.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::cmdline::sh_quote;
use crate::mux::{Mux, herdr_call};
use crate::seat::{self, At, COORDINATOR, Place, Read, Seat};
use crate::seat_move::{self, Facts, Notes, Old, Step, say};

/// What this process remembers of the move between passes.
#[derive(Default)]
pub(crate) struct Moving {
    /// Held by the one step that runs.
    busy: Arc<tokio::sync::Mutex<()>>,
    /// Failed starts of the coordinator on its way back.
    home_tries: std::sync::atomic::AtomicU32,
}

const HOME_TRIES: u32 = 3;
const START_LIMIT: Duration = Duration::from_secs(90);

impl super::Host {
    /// One step of a move, in a task of its own: ending and starting a program take minutes.
    pub(crate) fn seat_move_serve(self: &Arc<Self>) {
        if !matches!(self.cfg.mux, Mux::Joined(_)) {
            return;
        }
        let Read::Seat(seat) = seat::read(&self.cfg.data_dir) else {
            return;
        };
        if matches!(&seat.at, At::Seated { .. })
            || place(&seat.at).is_some_and(|p| p.session != self.cfg.session)
        {
            return;
        }
        let Ok(one) = self.moving.busy.clone().try_lock_owned() else {
            return;
        };
        let host = self.clone();
        tokio::spawn(async move {
            let _one = one;
            if let Err(e) = host.seat_step(&seat).await {
                eprintln!("agent-fleet host: coordinator move: {e:#}");
            }
        });
    }

    async fn seat_step(&self, seat: &Seat) -> Result<()> {
        let data = &self.cfg.data_dir;
        let notes = seat_move::noted(data).filter(|n| n.attempt == seat.attempt);
        let facts = self.seat_facts(seat, notes.as_ref()).await;
        match seat_move::due(&seat.at, &facts) {
            Step::Wait => Ok(()),
            Step::Abort(why) => self.abort_move(seat, &why),
            Step::EndOld => {
                let pane = notes
                    .and_then(|n| n.pane)
                    .context("no pane is noted for the old coordinator")?;
                say(data, "the coordinator is at rest: asking it to /exit");
                match crate::rotate::end_session(self.cfg.mux.agents(), &pane).await {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        self.abort_move(seat, &format!("the coordinator would not end: {e:#}"))
                    }
                }
            }
            Step::OldEnded => {
                let place = place(&seat.at).context("the seat names no chat server")?;
                if let Some(pane) = notes.and_then(|n| n.pane) {
                    self.close_pane(&pane).await?;
                }
                self.move_to(seat, At::OldEnded(place.clone()))?;
                say(data, "the old coordinator has ended and its pane is closed");
                Ok(())
            }
            Step::StartChat => {
                let notes = notes.context("the move's notes are gone")?;
                if let Err(e) = self.start_chat(seat, &notes).await {
                    let why = format!("the chat did not start: {e:#}");
                    // The seat as it is now: `starting` once the word was written.
                    let Read::Seat(now) = seat::read(data) else {
                        bail!("{why}; and the seat cannot be read");
                    };
                    self.return_home(&now, &why, None)?;
                }
                Ok(())
            }
            Step::Seated(thread) => {
                let At::Starting { place, .. } = &seat.at else {
                    bail!("seated is due only while starting");
                };
                let at = At::Seated {
                    place: place.clone(),
                    thread: thread.clone(),
                };
                self.move_to(seat, at)?;
                say(
                    data,
                    &format!("the coordinator sits in the chat {thread}: pin it in T3 Code"),
                );
                Ok(())
            }
            Step::Return(why) => {
                let thread = seat::claimed(data, &seat.attempt);
                self.return_home(seat, &why, thread)
            }
            Step::StartHome => self.start_home(seat).await,
            Step::Done => {
                seat::remove(data)?;
                say(data, "the coordinator is home");
                Ok(())
            }
        }
    }

    async fn seat_facts(&self, seat: &Seat, notes: Option<&Notes>) -> Facts {
        let data = &self.cfg.data_dir;
        let age = std::fs::metadata(seat::path(data))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .unwrap_or_default();
        let listed: Option<Value> = herdr_call(self.cfg.mux.agents(), "agent.list", json!({}))
            .await
            .ok();
        let agents = listed.as_ref().and_then(|l| l["agents"].as_array());
        let named = |a: &&Value| a["name"] == COORDINATOR;
        let pane = notes.and_then(|n| n.pane.as_deref());
        let old = match agents {
            None => Old::Unknown,
            Some(all) => {
                let in_pane = all
                    .iter()
                    .find(|a| pane.is_some() && a["pane_id"].as_str() == pane);
                match in_pane.or_else(|| all.iter().find(named)) {
                    None => Old::Gone,
                    Some(a) if matches!(a["agent_status"].as_str(), Some("idle" | "done")) => {
                        Old::Resting
                    }
                    Some(_) => Old::Working,
                }
            }
        };
        let ready = match (&seat.at, place(&seat.at), &self.cfg.mux) {
            (At::Agreed(_) | At::OldEnded(_), Some(place), Mux::Joined(j)) => {
                // Asked again here: the app may have been started anew, from a pane, while
                // the old coordinator came to rest.
                let ready = async {
                    j.ready(place).await?;
                    let now = seat::server()?;
                    let noted = notes.and_then(|n| n.server);
                    if noted.is_some_and(|was| was != (now.pid, now.started)) {
                        say(
                            data,
                            "T3 Code was started anew since the yes; checked again",
                        );
                    }
                    anyhow::Ok(())
                };
                ready.await.map_err(|e| format!("{e:#}"))
            }
            _ => Ok(()),
        };
        let claimed = match (&seat.at, &self.cfg.mux, seat::claimed(data, &seat.attempt)) {
            (At::Starting { place, .. }, Mux::Joined(j), Some(thread)) => {
                j.has_thread(place, &thread).await.then_some(thread)
            }
            _ => None,
        };
        Facts {
            ready,
            old,
            claimed,
            home_up: agents.is_some_and(|all| all.iter().any(|a| named(&a))),
            age,
        }
    }

    /// Writes the seat by its table, if it is still the move `seat` was read from.
    fn move_to(&self, seat: &Seat, to: At) -> Result<()> {
        let data = &self.cfg.data_dir;
        let _held = seat::lock(data)?;
        match seat::read(data) {
            Read::Seat(now) if now == *seat => seat::write(data, &now.advance(&seat.attempt, to)?),
            now => bail!("the seat changed under this step: {now:?}"),
        }
    }

    fn abort_move(&self, seat: &Seat, why: &str) -> Result<()> {
        self.move_to(seat, At::Home)?;
        say(
            &self.cfg.data_dir,
            &format!("given up, the coordinator stays where it was: {why}"),
        );
        seat::remove(&self.cfg.data_dir)
    }

    fn return_home(&self, seat: &Seat, why: &str, thread: Option<String>) -> Result<()> {
        let place = place(&seat.at)
            .context("the seat names no chat server")?
            .clone();
        self.move_to(seat, At::Returning { place, thread })?;
        say(
            &self.cfg.data_dir,
            &format!(
                "{why}: starting the coordinator where it was; archive the move's chat, if it made one"
            ),
        );
        Ok(())
    }

    async fn close_pane(&self, pane: &str) -> Result<()> {
        match herdr_call(
            self.cfg.mux.agents(),
            "pane.close",
            json!({ "pane_id": pane }),
        )
        .await
        {
            Err(e) if !crate::mux::mux_gone(&e, &["pane_not_found"]) => {
                Err(e.context(format!("close the old coordinator's pane {pane}")))
            }
            _ => Ok(()),
        }
    }

    /// The new chat: its folder first, then the word it claims the role with, then the chat.
    async fn start_chat(&self, seat: &Seat, notes: &Notes) -> Result<()> {
        let data = &self.cfg.data_dir;
        let At::OldEnded(place) = &seat.at else {
            bail!("a chat starts only after the old coordinator ended");
        };
        let Mux::Joined(joined) = &self.cfg.mux else {
            bail!("this host has no joined port");
        };
        let t3 = joined.t3_program().context("no `t3` program")?;
        let exe = crate::cmdline::this_exe()?;
        let config = self.cfg.config_dir.as_deref().context("no config dir")?;
        let prompt = crate::setup::coordinator_prompt(config)?;
        crate::chat_folder::write_for_move(data, &exe, &prompt)?;
        let folder = crate::chat_folder::path(data);
        let word = ulid::Ulid::new().to_string();
        let message = crate::chat_folder::first_message(&exe, &word);
        self.move_to(
            seat,
            At::Starting {
                place: place.clone(),
                word,
            },
        )?;
        say(data, "starting the coordinator's chat");
        // Refused for a folder that is a project already; the start says what is wrong.
        let _ = run(
            &t3,
            &["project", "add"],
            &folder,
            &["--title", "coordinator"],
        )
        .await;
        let flags = [
            message.as_str(),
            "--title",
            COORDINATOR,
            "--provider",
            "claudeAgent",
            "--model",
            &notes.model,
            "--json",
        ];
        run(&t3, &["thread", "start"], &folder, &flags).await
    }

    /// The coordinator where it was, started the way a person starts it, so that its start is
    /// recorded anew (#2215).
    async fn start_home(&self, seat: &Seat) -> Result<()> {
        use std::sync::atomic::Ordering::Relaxed;
        let data = &self.cfg.data_dir;
        let tries = self.moving.home_tries.load(Relaxed);
        if tries >= HOME_TRIES {
            return Ok(());
        }
        self.moving.home_tries.store(tries + 1, Relaxed);
        let place = place(&seat.at).context("the seat names no chat server")?;
        if let Err(e) = self.start_in_pane(&place.program).await {
            let next = match tries + 1 < HOME_TRIES {
                true => "trying again".to_string(),
                false => format!(
                    "{} until the host restarts: start it by hand with `agent-fleet coordinator \
                     claude` in a herdr pane",
                    seat_move::GAVE_UP
                ),
            };
            say(
                data,
                &format!("the coordinator did not start: {e:#}; {next}"),
            );
        }
        Ok(())
    }

    async fn start_in_pane(&self, program: &str) -> Result<()> {
        let sock = self.cfg.mux.agents().clone();
        let Mux::Herdr(socket) = &sock else {
            bail!("only herdr can be typed into here");
        };
        let config = self.cfg.config_dir.as_deref().context("no config dir")?;
        let folder = match crate::rotate::coordinator_folder(config)? {
            Some(folder) => folder,
            None => (self.cfg.checkouts_now()?.into_values().next())
                .context("no repository is connected")?,
        };
        let made = herdr_call(
            &sock,
            "workspace.create",
            json!({ "cwd": folder, "label": COORDINATOR }),
        )
        .await?;
        let pane = made["root_pane"]["pane_id"]
            .as_str()
            .context("no pane id")?;
        let fleet = crate::chat_folder::remembered().context("the host kept no fleet name")?;
        for (key, value) in fleet.env() {
            let line = format!("export {}", sh_quote(&format!("{key}={value}")));
            let input = json!({ "pane_id": pane, "text": line, "keys": ["enter"] });
            herdr_call(&sock, "pane.send_input", input).await?;
        }
        let mut start = tokio::process::Command::new(crate::cmdline::this_exe()?);
        start
            .args(["coordinator", program, "--pane", pane])
            .envs(fleet.env())
            .env("HERDR_SOCKET_PATH", socket)
            .env("HERDR_SESSION", &self.cfg.session)
            .current_dir(&folder)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let out = tokio::time::timeout(START_LIMIT, start.output())
            .await
            .map_err(|_| anyhow!("the start did not end"))??;
        if !out.status.success() {
            // The pane holds no coordinator: not left for the next try to add to.
            let _ = self.close_pane(pane).await;
            bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(())
    }
}

fn place(at: &At) -> Option<&Place> {
    match at {
        At::Home => None,
        At::Agreed(place) | At::OldEnded(place) => Some(place),
        At::Starting { place, .. } | At::Seated { place, .. } | At::Returning { place, .. } => {
            Some(place)
        }
    }
}

/// `t3 <what> <folder> <more>`, from the folder's own place.
async fn run(t3: &PathBuf, what: &[&str], folder: &Path, more: &[&str]) -> Result<()> {
    let mut command = tokio::process::Command::new(t3);
    command
        .args(what)
        .arg(folder)
        .args(more)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(START_LIMIT, command.output())
        .await
        .map_err(|_| anyhow!("`t3 {}` did not end", what.join(" ")))?
        .with_context(|| format!("start {}", t3.display()))?;
    if !out.status.success() {
        bail!(
            "`t3 {}`: {}",
            what.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}
