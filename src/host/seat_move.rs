//! The host's side of a coordinator's move (#2227): it reads the facts `crate::seat_move` wants
//! and does the step that is due. It is the only writer of the seat after the person's yes,
//! and each write names the move's attempt, so a late step of an earlier move is refused.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::cmdline::sh_quote;
use crate::mux::{HeldUp, Mux, ServerId, T3Code, T3Settings, herdr_call, mux_gone, running_agent};
use crate::seat::{self, At, COORDINATOR, Place, Read, Seat};
use crate::seat_move::{self, Facts, Leaving, Notes, Old, Step, say};

/// What this process remembers of the move between passes.
#[derive(Default)]
pub(crate) struct Moving {
    /// Held by the one step that runs.
    busy: Arc<tokio::sync::Mutex<()>>,
    /// Starts of the coordinator on its way back.
    home_tries: std::sync::Mutex<Tries>,
    /// Since when the old coordinator's pane holds nobody, and since when none is listed.
    old_empty: Held,
    /// Since when the old one, asked to leave, has been at rest.
    old_rests: Held,
    /// The last reason said for holding `/exit` back.
    held_back: std::sync::Mutex<String>,
    home_empty: Held,
    /// A chat was just seated: the panes are read at once, not at the next slow re-read.
    pub(super) seated: tokio::sync::Notify,
    /// What the log last said holds the new chat up.
    held_up: std::sync::Mutex<Option<HeldUp>>,
    /// A refusal began or ended: the host reports now, not at its next minute.
    pub(super) report_now: tokio::sync::Notify,
}

/// Counted for one move: another attempt starts from none.
#[derive(Default)]
struct Tries {
    attempt: String,
    made: u32,
}

impl Tries {
    /// The number of the start that may be made now, if one may.
    fn next(&mut self, attempt: &str) -> Option<u32> {
        if self.attempt != attempt {
            *self = Tries {
                attempt: attempt.to_string(),
                made: 0,
            };
        }
        (self.made < HOME_TRIES).then(|| {
            self.made += 1;
            self.made
        })
    }
}

/// Since when something of one move was seen empty.
type Held = std::sync::Mutex<Option<(String, Instant)>>;

/// One look proves nothing: a multiplexer that just restarted lists nobody yet.
#[cfg(not(test))]
const EMPTY_HOLDS: Duration = Duration::from_secs(30);
#[cfg(test)]
const EMPTY_HOLDS: Duration = Duration::from_millis(100);

/// At rest this long after an `/exit`, past the wait for its end: it did not take it.
#[cfg(not(test))]
const IGNORED_AFTER: Duration = Duration::from_secs(10 * 60);
#[cfg(test)]
const IGNORED_AFTER: Duration = Duration::from_millis(100);

/// Whether `so` has held for `holds`, now that it was looked at once more.
fn held(slot: &Held, attempt: &str, so: bool, holds: Duration) -> bool {
    let mut since = slot.lock().unwrap();
    match &*since {
        _ if !so => *since = None,
        Some((of, at)) if of == attempt => return at.elapsed() >= holds,
        _ => *since = Some((attempt.to_string(), Instant::now())),
    }
    false
}

const HOME_TRIES: u32 = 3;

/// What a noted pane holds, as its own multiplexer answers.
enum InPane {
    /// An agent named `coordinator`, with its status.
    Coordinator(String),
    /// An agent of another name, or of none.
    Another { named: bool },
    /// No agent: a shell, or no pane.
    Nobody,
    /// The multiplexer did not say.
    Unsure,
}
const START_LIMIT: Duration = Duration::from_secs(90);
/// The launch's token ends by itself after this, should revoking it fail.
const LAUNCH_TTL: &str = "5m";

impl super::Host {
    /// One step of a move, in a task of its own: ending and starting a program take minutes.
    pub(crate) fn seat_move_serve(self: &Arc<Self>) {
        if !matches!(self.cfg.mux, Mux::Joined(_)) {
            return;
        }
        self.end_left_launch();
        // Before the returns below: a seated or removed seat ends a refusal.
        self.say_held_up();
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

    fn end_left_launch(self: &Arc<Self>) {
        let Mux::Joined(joined) = &self.cfg.mux else {
            return;
        };
        if !self.cfg.data_dir.join(seat::LAUNCH).exists() {
            return;
        }
        // Not while a step runs: its own launch is still using the session.
        let (Ok(one), Some(t3)) = (
            self.moving.busy.clone().try_lock_owned(),
            joined.t3_program(),
        ) else {
            return;
        };
        let data = self.cfg.data_dir.clone();
        tokio::spawn(async move {
            let _one = one;
            end_launch(&data, &t3).await;
        });
    }

    /// Says once in the log what holds the new chat up, for the command that waits on it: it has
    /// not begun, and the command waits on, or it stopped before it took its place; again when
    /// it went on and stopped anew. The host reports at once when a stop begins and ends.
    pub(super) fn say_held_up(&self) {
        let Mux::Joined(joined) = &self.cfg.mux else {
            return;
        };
        let now = joined.new_held_up();
        let was = std::mem::replace(&mut *self.moving.held_up.lock().unwrap(), now);
        if was == now {
            return;
        }
        match now {
            Some(HeldUp::NotBegun) => say(&self.cfg.data_dir, seat_move::NOT_BEGUN),
            Some(HeldUp::Stopped) => say(&self.cfg.data_dir, crate::state::AWAY_NEW_REFUSED),
            None => {}
        }
        if [was, now].contains(&Some(HeldUp::Stopped)) {
            self.moving.report_now.notify_one();
        }
    }

    async fn seat_step(&self, seat: &Seat) -> Result<()> {
        let data = &self.cfg.data_dir;
        let notes = seat_move::noted(data).filter(|n| n.attempt == seat.attempt);
        let facts = self.seat_facts(seat, notes.as_ref()).await;
        match seat_move::due(&seat.at, &facts) {
            Step::Wait => Ok(()),
            Step::Abort(why) => self.abort_move(seat, &why).await,
            Step::EndOld => {
                let pane = notes
                    .and_then(|n| n.pane)
                    .context("no pane is noted for the old coordinator")?;
                self.end_old(seat, &pane).await
            }
            Step::OldEnded => {
                // An empty pane proves nothing of a session the program can move away (#2409).
                if let Some(held) = notes.as_ref().and_then(|n| n.old.as_ref()) {
                    if crate::ended::ask(held, true) != crate::ended::Answer::Ended {
                        match crate::rotate::end_left(held).await {
                            Ok(left) => left.iter().for_each(|l| say(data, l)),
                            Err(e) => {
                                let why = format!(
                                    "the old coordinator left its pane, and its conversation may \
                                     still run: {e:#}. To go on: {}",
                                    seat_move::LOOK_FIRST
                                );
                                return self.no_successor(seat, &why).await;
                            }
                        }
                    }
                    if let Some(unseen) = crate::ended::unseen(held) {
                        say(data, unseen);
                    }
                } else {
                    // Nothing told its session apart: the pane was the whole proof.
                    say(data, crate::ended::PANE_ONLY);
                }
                let place = place(&seat.at).context("the seat names no chat server")?;
                if let Some(Notes {
                    pane: Some(pane),
                    pane_server,
                    ..
                }) = &notes
                {
                    self.close_proved(pane, pane_server.as_ref()).await?;
                }
                self.move_to(seat, At::OldEnded(place.clone()))?;
                say(data, "the old coordinator has ended");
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
            Step::Seated(thread) => self.seat_chat(seat, thread),
            Step::Return(why) => {
                let thread = seat::claimed(data, &seat.attempt);
                self.return_home(seat, &why, thread)
            }
            Step::StartHome => self.start_home(seat).await,
            Step::Done => {
                *self.moving.home_tries.lock().unwrap() = Tries::default();
                let old = notes.as_ref().and_then(|n| n.old.as_ref());
                if let Some(held) = old.filter(|_| !facts.home_up)
                    && let Err(e) = crate::ended::unproved::add(data, held)
                {
                    say(data, &format!("{e:#}"));
                }
                self.finish(seat).await?;
                // Taken back after an `/exit`, the old one may leave a moment later.
                match facts.home_up {
                    true => say(data, "the coordinator is home"),
                    false => say(
                        data,
                        &format!(
                            "the move is taken back, and no coordinator is listed: {}",
                            seat_move::LOOK_FIRST
                        ),
                    ),
                }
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
        let listed_named = agents.is_some_and(|all| all.iter().any(|a| named(&a)));
        let old = match notes.and_then(|n| n.pane.as_deref()) {
            Some(pane) if matches!(seat.at, At::Agreed(_)) => {
                let notes = notes.expect("the pane came from them");
                self.old_in(seat, notes, pane, listed_named).await
            }
            _ => Old::Unknown,
        };
        let asked = notes.filter(|n| n.asked && matches!(seat.at, At::Agreed(_)));
        let hold = match (
            &seat.at,
            place(&seat.at),
            notes.and_then(|n| n.pane.as_deref()),
        ) {
            (At::Agreed(_), Some(place), Some(pane)) if old == Old::Resting && asked.is_none() => {
                self.hold_exit(pane, &place.program).await
            }
            _ => None,
        };
        let rests = asked.is_some() && old == Old::Resting;
        let ignored = held(&self.moving.old_rests, &seat.attempt, rests, IGNORED_AFTER);
        let leaving = match asked {
            Some(n) if old != Old::Gone => match &n.pane {
                Some(pane)
                    if ignored
                        || crate::rotate::exit_dialog_open(self.cfg.mux.agents(), pane).await =>
                {
                    Leaving::Stays
                }
                _ => Leaving::Asked,
            },
            Some(_) => Leaving::Asked,
            None => Leaving::NotAsked,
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
            leaving,
            hold,
            claimed,
            home_up: listed_named,
            home_gone: held(
                &self.moving.home_empty,
                &seat.attempt,
                matches!(seat.at, At::Returning { .. }) && agents.is_some() && !listed_named,
                EMPTY_HOLDS,
            ),
            age,
        }
    }

    /// Asks the old coordinator to `/exit`. From the moment it is noted as asked nothing gives
    /// the move up but proof that it stays: a call that failed may still have typed the line.
    async fn end_old(&self, seat: &Seat, pane: &str) -> Result<()> {
        let data = &self.cfg.data_dir;
        let program = &place(&seat.at)
            .context("the seat names no chat server")?
            .program;
        // The chat would find no guard: before the old one is told to end.
        if let Err(e) = crate::lean::guard::admitted(None).await {
            return self.abort_move(seat, &format!("{e:#}")).await;
        }
        let sock = self.cfg.mux.agents();
        {
            // No doorbell is typed between the look and the line.
            let Some(_typing) = self.typing_lock().await else {
                return Ok(());
            };
            // Looked at again, right before: only the coordinator is sent it, at rest, with
            // nothing typed.
            let resting = matches!(self.holds(pane).await,
                InPane::Coordinator(status) if matches!(status.as_str(), "idle" | "done"));
            if !resting
                || self.hold_exit(pane, program).await.is_some()
                || !matches!(
                    crate::stuck::box_to_type(sock, pane, program).await,
                    Ok(None)
                )
            {
                return Ok(());
            }
            // What tells its session apart, while the pane still holds it (#2409).
            let looked = match crate::ended::capture(sock, pane).await {
                Ok(held) => match held.as_ref().map(crate::ended::elsewhere) {
                    Some(moved) => moved.map(|moved| (held, moved)),
                    None => Ok((held, false)),
                },
                Err(e) => Err(e),
            };
            let (held, moved) = match looked {
                Ok(looked) => looked,
                Err(e) => {
                    let why = format!("whether it would end for good is not known: {e:#}");
                    return self.abort_move(seat, &why).await;
                }
            };
            // Before anything of it ends: a chat beside an earlier coordinator would be a second
            // one, and with this one gone nobody would be left in charge (#2828).
            if let Some(what) = crate::ended::unproved::blocks_beside(data, held.as_ref()) {
                return self.stay(seat, &seat_move::not_moved(&what)).await;
            }
            seat_move::update(data, &seat.attempt, |n| n.old = held.clone())?;
            // Already in the background, and the pane only views it: `/exit` would end nothing.
            if let Some(held) = held.as_ref().filter(|_| moved) {
                return match crate::rotate::end_moved(sock, pane, held).await {
                    Ok(left) => {
                        left.iter().for_each(|l| say(data, l));
                        seat_move::update(data, &seat.attempt, |n| n.asked = true)
                    }
                    Err(e) if e.is::<crate::rotate::AtShell>() => {
                        self.no_successor(seat, &format!("{e:#}")).await
                    }
                    Err(e) => {
                        let why = format!(
                            "it runs in the background and was not ended, so it is still the \
                             coordinator: {e:#}"
                        );
                        self.abort_move(seat, &why).await
                    }
                };
            }
            say(data, "the coordinator is at rest: asking it to /exit");
            seat_move::update(data, &seat.attempt, |n| n.asked = true)?;
            if let Err(e) = crate::rotate::ask_exit(sock, pane).await {
                say(data, &format!("{e:#}: it may have arrived all the same"));
            }
        }
        let held = seat_move::noted(data).and_then(|n| n.old);
        match crate::rotate::await_exit(sock, pane, program, held.as_ref()).await {
            Ok(left) => left.iter().for_each(|l| say(data, l)),
            Err(e) if e.is::<crate::rotate::AtShell>() => {
                return self.no_successor(seat, &format!("{e:#}")).await;
            }
            Err(e) => say(
                data,
                &format!(
                    "the coordinator has not left yet ({e:#}): watching it; `agent-fleet \
                     coordinator move --to herdr` gives the move up"
                ),
            ),
        }
        Ok(())
    }

    /// Gives the move up where no coordinator may be left to hear it: the standing leads do.
    async fn no_successor(&self, seat: &Seat, why: &str) -> Result<()> {
        // Noted before the leads are told, one of whom may start the next one (#2409).
        let data = &self.cfg.data_dir;
        let old = seat_move::noted(data).filter(|n| n.attempt == seat.attempt);
        if let Some(held) = old.and_then(|n| n.old)
            && let Err(e) = crate::ended::unproved::add(data, &held)
        {
            say(data, &format!("{e:#}"));
        }
        say(
            &self.cfg.data_dir,
            &format!(
                "given up, no chat is started and {}: {why}",
                seat_move::NO_COORDINATOR
            ),
        );
        // Said first: a command that sees the seat at home reads this line with it.
        self.move_to(seat, At::Home)?;
        match self.view() {
            Ok(view) => {
                for to in crate::rotate::failure_recipients(&view.state, true) {
                    let text = format!("coordinator move: no chat is started: {why}");
                    if !self.tell_ref(to, "BLOCKED", "coordinator-move", text).await {
                        say(&self.cfg.data_dir, "the leads were not told");
                    }
                }
            }
            Err(e) => say(
                &self.cfg.data_dir,
                &format!("the leads were not told: {e:#}"),
            ),
        }
        self.finish(seat).await
    }

    /// Why nothing may be typed into `pane` now: `/exit` behind a draft would send the draft.
    async fn hold_exit(&self, pane: &str, program: &str) -> Option<String> {
        let params = json!({ "target": pane, "source": "visible", "format": "ansi",
            "strip_ansi": false });
        let got: Result<Value> = herdr_call(self.cfg.mux.agents(), "agent.read", params).await;
        let ansi = got
            .ok()
            .and_then(|v| v["read"]["text"].as_str().map(str::to_string));
        // The list of sessions has a prompt line too, and it reads as a draft: named first.
        let listed = crate::stuck::screen_of(self, pane)
            .await
            .is_some_and(|t| crate::program::screen::session_list(Some(program), &t));
        let why = match ansi.map(|a| crate::program::screen::typed(program, &a)) {
            _ if listed => Some(
                "its pane shows the program's list of sessions: open the coordinator there (enter)",
            ),
            Some(Some(false)) => None,
            Some(Some(true)) => Some("its prompt line holds an unsent draft"),
            Some(None) => Some("its prompt line is not on the screen (a dialog?)"),
            None => Some("its screen cannot be read"),
        }
        .map(str::to_string);
        let mut said = self.moving.held_back.lock().unwrap();
        if let Some(why) = why.as_ref().filter(|why| **why != *said) {
            say(
                &self.cfg.data_dir,
                &format!("waiting to ask the coordinator to /exit: {why}"),
            );
        }
        *said = why.clone().unwrap_or_default();
        why
    }

    async fn holds(&self, pane: &str) -> InPane {
        let asked = herdr_call(
            self.cfg.mux.agents(),
            "agent.get",
            json!({ "target": pane }),
        )
        .await;
        match asked {
            Ok(got) if running_agent(&got).is_some() => match got["agent"]["name"].as_str() {
                Some(COORDINATOR) => InPane::Coordinator(
                    got["agent"]["agent_status"]
                        .as_str()
                        .unwrap_or_default()
                        .into(),
                ),
                other => InPane::Another {
                    named: other.is_some_and(|n| !n.is_empty()),
                },
            },
            Ok(got) if got.get("agent").is_some() => InPane::Nobody,
            Err(e)
                if format!("{e:#}").contains("agent_not_found")
                    || mux_gone(&e, &["pane_not_found", "terminal_not_found"]) =>
            {
                InPane::Nobody
            }
            _ => InPane::Unsure,
        }
    }

    /// Whether the multiplexer's server is still the one `noted`.
    async fn same_server(&self, noted: Option<&ServerId>) -> bool {
        match (noted, self.cfg.mux.agents().server().await) {
            (Some(was), Ok(now)) => *was == now,
            _ => false,
        }
    }

    /// The old coordinator, asked of its own pane: a list may not name it yet.
    async fn old_in(&self, seat: &Seat, notes: &Notes, pane: &str, listed_named: bool) -> Old {
        let held_by = self.holds(pane).await;
        let server = notes.pane_server.as_ref();
        // Noted while the pane is proved to hold the coordinator.
        if server.is_none()
            && matches!(held_by, InPane::Coordinator(_))
            && let Ok(now) = self.cfg.mux.agents().server().await
        {
            let noted = seat_move::update(&self.cfg.data_dir, &seat.attempt, |n| {
                n.pane_server = Some(now)
            });
            if let Err(e) = noted {
                eprintln!("agent-fleet host: coordinator move: {e:#}");
            }
        }
        // An unnamed agent under another server may be the old one, resumed: not known.
        let empty = match held_by {
            InPane::Nobody | InPane::Another { named: true } => true,
            InPane::Another { named: false } => self.same_server(server).await,
            _ => false,
        };
        let gone = empty && !listed_named;
        if held(&self.moving.old_empty, &seat.attempt, gone, EMPTY_HOLDS) {
            return Old::Gone;
        }
        match held_by {
            InPane::Coordinator(status) if matches!(status.as_str(), "idle" | "done") => {
                Old::Resting
            }
            InPane::Coordinator(_) => Old::Working,
            _ => Old::Unknown,
        }
    }

    /// Closes `pane` only on proof that it is still the one noted: it carries the name
    /// `coordinator`, or holds nobody under the server it was noted under. Else it is left
    /// open and said so: it may be a person's shell by now.
    async fn close_proved(&self, pane: &str, noted: Option<&ServerId>) -> Result<()> {
        let asked = herdr_call(
            self.cfg.mux.agents(),
            "agent.get",
            json!({ "target": pane }),
        )
        .await;
        let ours = match asked {
            Ok(got) => match got["agent"]["name"].as_str() {
                Some(COORDINATOR) => true,
                _ => running_agent(&got).is_none() && self.same_server(noted).await,
            },
            Err(e) if mux_gone(&e, &["pane_not_found", "terminal_not_found"]) => return Ok(()),
            Err(e) if format!("{e:#}").contains("agent_not_found") => self.same_server(noted).await,
            Err(e) => return Err(e.context(format!("look at {pane}"))),
        };
        if ours {
            return self.close_pane(pane).await;
        }
        say(
            &self.cfg.data_dir,
            &format!("pane {pane} is left open: it is not proved to be the one the move noted"),
        );
        Ok(())
    }

    /// Ends a move: its files go under the lock, and only while the seat is still this move's,
    /// so that the next one's are never taken. Then its token's session is ended.
    async fn finish(&self, seat: &Seat) -> Result<()> {
        let data = &self.cfg.data_dir;
        let session = {
            let _held = seat::lock(data)?;
            match seat::read(data) {
                Read::Seat(now) if now.attempt == seat.attempt => {
                    let session = std::fs::read_to_string(data.join(seat::SESSION)).ok();
                    seat::remove(data)?;
                    session
                }
                _ => return Ok(()),
            }
        };
        if let Some(id) = session {
            self.end_session_of_move(id.trim()).await;
        }
        Ok(())
    }

    /// Seats the chat, if its claim still stands: under the lock the chat takes it back under.
    fn seat_chat(&self, seat: &Seat, thread: String) -> Result<()> {
        let data = &self.cfg.data_dir;
        let At::Starting { place, .. } = &seat.at else {
            bail!("seated is due only while starting");
        };
        let at = At::Seated {
            place: place.clone(),
            thread: thread.clone(),
        };
        {
            let _held = seat::lock(data)?;
            match seat::read(data) {
                Read::Seat(now) if now == *seat => {
                    if seat::claimed(data, &seat.attempt).as_ref() != Some(&thread) {
                        return Ok(());
                    }
                    seat::write(data, &now.advance(&seat.attempt, at)?)?;
                    self.moving.seated.notify_one();
                }
                now => bail!("the seat changed under this step: {now:?}"),
            }
        }
        say(
            data,
            &format!("the coordinator sits in the chat {thread}: pin it in T3 Code"),
        );
        Ok(())
    }

    /// Ends the token the host read the chat with. A failure is said, and stops nothing.
    async fn end_session_of_move(&self, id: &str) {
        let Mux::Joined(joined) = &self.cfg.mux else {
            return;
        };
        let revoked = match joined.t3_program() {
            Some(t3) => seat::revoke(&t3, id, START_LIMIT).await,
            None => Err(anyhow!("no `t3` program")),
        };
        if let Err(e) = revoked {
            say(
                &self.cfg.data_dir,
                &format!(
                    "the host's T3 Code token was not ended ({e:#}): `t3 auth session revoke {id}`"
                ),
            );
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

    async fn abort_move(&self, seat: &Seat, why: &str) -> Result<()> {
        let line = format!("given up, the coordinator stays where it was: {why}");
        self.stay(seat, &line).await
    }

    /// Ends a move that touched nothing, with `line` in the log.
    async fn stay(&self, seat: &Seat, line: &str) -> Result<()> {
        self.move_to(seat, At::Home)?;
        say(&self.cfg.data_dir, line);
        self.finish(seat).await
    }

    fn return_home(&self, seat: &Seat, why: &str, thread: Option<String>) -> Result<()> {
        let place = place(&seat.at)
            .context("the seat names no chat server")?
            .clone();
        self.move_to(seat, At::Returning { place, thread })?;
        say(
            &self.cfg.data_dir,
            &format!(
                "{why}: starting the coordinator where it was; archive the move's chat, if it made \
                 one: it may still believe it is the coordinator"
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
        // Since `old_ended` there may have been a restart and any wait: asked once more
        // (#2409). What runs now began after the move ended the old one, so it is left alone.
        let runs = |held| crate::ended::ask(held, true) != crate::ended::Answer::Ended;
        if notes.old.as_ref().is_some_and(runs) {
            let why = format!(
                "the old coordinator's conversation runs again, or whether it does is not \
                 known. To go on: {}",
                seat_move::LOOK_FIRST
            );
            return self.no_successor(seat, &why).await;
        }
        // The gate of every other start. The one this move ended is proved so and passes; what
        // was noted since `/exit` does not.
        if let Some(why) = crate::ended::unproved::refusal(data) {
            return self.no_successor(seat, &why).await;
        }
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
        let launch = async |token: String| {
            let settings = T3Settings {
                url: place.url.clone(),
                token_file: place.token_file.clone(),
                project: String::new(),
                data_dir: data.clone(),
            };
            let server = T3Code::new(settings, "")?.holding(token);
            let launched = server
                .launch_asking(&folder, COORDINATOR, &notes.model, &message)
                .await?;
            if let Some(thread) = launched {
                note_launch(data, &seat.attempt, &thread);
            }
            Ok(())
        };
        with_launch_token(data, &t3, launch).await
    }

    /// The coordinator where it was, started the way a person starts it, so that its start is
    /// recorded anew (#2215).
    async fn start_home(&self, seat: &Seat) -> Result<()> {
        let data = &self.cfg.data_dir;
        // A start cut off before it was seen to the end: one coordinator or none first.
        let left = seat_move::noted(data)
            .filter(|n| n.attempt == seat.attempt)
            .and_then(|n| Some((n.home_pane?, n.home_server)));
        if let Some((pane, server)) = left {
            let kept = self.settle(&pane, server.as_ref()).await?;
            seat_move::update(data, &seat.attempt, |n| n.home_pane = None)?;
            if kept {
                return Ok(());
            }
        }
        let Some(made) = self.moving.home_tries.lock().unwrap().next(&seat.attempt) else {
            return Ok(());
        };
        let place = place(&seat.at).context("the seat names no chat server")?;
        if let Err(e) = self.start_in_pane(seat, &place.program).await {
            let next = match made < HOME_TRIES {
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

    /// After a start that did not end well: the coordinator in `pane` is kept (`true`). An
    /// agent with no name is named only under the server the pane was noted under; a pane with
    /// nobody is closed only on proof. Anything else is left alone.
    async fn settle(&self, pane: &str, noted: Option<&ServerId>) -> Result<bool> {
        match self.holds(pane).await {
            InPane::Coordinator(_) => Ok(true),
            InPane::Another { named: false } if self.same_server(noted).await => {
                let named = json!({ "target": pane, "name": COORDINATOR });
                herdr_call(self.cfg.mux.agents(), "agent.rename", named)
                    .await
                    .with_context(|| format!("name the coordinator in {pane}"))?;
                Ok(true)
            }
            InPane::Another { .. } => {
                say(
                    &self.cfg.data_dir,
                    &format!("pane {pane} is left alone: an agent the move did not start is in it"),
                );
                Ok(false)
            }
            InPane::Nobody => {
                self.close_proved(pane, noted).await?;
                Ok(false)
            }
            InPane::Unsure => bail!("cannot see what runs in {pane}"),
        }
    }

    async fn start_in_pane(&self, seat: &Seat, program: &str) -> Result<()> {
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
        let data = &self.cfg.data_dir;
        let noted = Some(pane.to_string());
        let server = self.cfg.mux.agents().server().await.ok();
        seat_move::update(data, &seat.attempt, |n| {
            n.home_pane = noted;
            n.home_server = server.clone();
        })?;
        let started = self
            .type_start(&seat.attempt, program, pane, &folder, socket)
            .await;
        if let Err(e) = started {
            // Whatever the start left is seen to before another one is made.
            let kept = self.settle(pane, server.as_ref()).await?;
            seat_move::update(data, &seat.attempt, |n| n.home_pane = None)?;
            return match kept {
                true => Ok(()),
                false => Err(e),
            };
        }
        seat_move::update(data, &seat.attempt, |n| n.home_pane = None)
    }

    async fn type_start(
        &self,
        attempt: &str,
        program: &str,
        pane: &str,
        folder: &Path,
        socket: &Path,
    ) -> Result<()> {
        let sock = self.cfg.mux.agents();
        let fleet = crate::chat_folder::remembered().context("the host kept no fleet name")?;
        for (key, value) in fleet.env() {
            let line = format!("export {}", sh_quote(&format!("{key}={value}")));
            let input = json!({ "pane_id": pane, "text": line, "keys": ["enter"] });
            herdr_call(sock, "pane.send_input", input).await?;
        }
        let mut start = tokio::process::Command::new(crate::cmdline::this_exe()?);
        start
            .args(["coordinator", program, "--pane", pane])
            .envs(fleet.env())
            .env(seat::ATTEMPT_ENV, attempt)
            .env("HERDR_SOCKET_PATH", socket)
            .env("HERDR_SESSION", &self.cfg.session)
            .current_dir(folder)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let out = tokio::time::timeout(START_LIMIT, start.output())
            .await
            .map_err(|_| anyhow!("the start did not end"))??;
        if !out.status.success() {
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

/// Notes the chat that was launched. It runs already, so a note that cannot be written takes
/// nothing back: a hook that runs in it still names it.
fn note_launch(data: &Path, attempt: &str, thread: &str) {
    if let Err(e) = seat::launched(data, attempt, thread) {
        let why = format!(
            "the new chat's id is not written down, so a first turn of it that fails is not \
             seen: {e:#}"
        );
        say(data, &why);
    }
}

/// Runs `launch` with a token that may act in T3 Code, made for it and ended right after,
/// whatever came of it (#2227). The token is only ever in memory.
async fn with_launch_token(
    data: &Path,
    t3: &Path,
    launch: impl AsyncFnOnce(String) -> Result<()>,
) -> Result<()> {
    let scopes = ["orchestration:read", "orchestration:operate"];
    let (session, token) = seat::issue(t3, START_LIMIT, &scopes, Some(LAUNCH_TTL)).await?;
    // The id is no secret: a host that dies here ends the session when it runs again.
    if let Err(e) = std::fs::write(data.join(seat::LAUNCH), &session) {
        end_session(data, t3, &session).await;
        return Err(e).context("write down the launch's session");
    }
    let done = launch(token).await;
    end_launch(data, t3).await;
    done
}

/// Ends the session a launch left.
async fn end_launch(data: &Path, t3: &Path) {
    let file = data.join(seat::LAUNCH);
    let Ok(session) = std::fs::read_to_string(&file) else {
        return;
    };
    end_session(data, t3, session.trim()).await;
    let _ = std::fs::remove_file(file);
}

async fn end_session(data: &Path, t3: &Path, session: &str) {
    if let Err(e) = seat::revoke(t3, session, START_LIMIT).await {
        say(
            data,
            &format!(
                "the token of the launch was not revoked ({e:#}): run `t3 auth session revoke \
                 {session}`; it ends by itself {LAUNCH_TTL} after it was made"
            ),
        );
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::{FakeHerdr, fake_host};

    fn place() -> Place {
        Place {
            session: "s".into(),
            program: "claude".into(),
            url: "http://127.0.0.1:1".into(),
            token_file: "t".into(),
        }
    }

    fn seat_at(data: &Path, at: At) -> Seat {
        let seat = Seat {
            version: 1,
            attempt: "one".into(),
            at,
        };
        seat::write(data, &seat).unwrap();
        seat
    }

    /// A `t3` of the test's own, by its path: notes what it is asked; a revoke exits `revoke`.
    fn pretend_t3(dir: &Path, revoke: u8) -> PathBuf {
        let file = dir.join("t3");
        let script = format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\n[ \"$3\" = revoke ] && exit {revoke}\n\
             echo '{{\"sessionId\":\"new\",\"token\":\"secret\"}}'\n",
            dir.join("asked").display()
        );
        crate::write_script(&file, &script);
        file
    }

    fn asked(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("asked")).unwrap_or_default()
    }

    #[tokio::test]
    async fn the_launchs_token_lives_in_memory_and_is_ended_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let t3 = pretend_t3(dir.path(), 0);
        with_launch_token(dir.path(), &t3, async |token| {
            assert_eq!(token, "secret");
            for file in std::fs::read_dir(dir.path()).unwrap() {
                let path = file.unwrap().path();
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                assert!(path == t3 || !text.contains("secret"), "{path:?} holds it");
            }
            Ok(())
        })
        .await
        .unwrap();
        let asked = asked(dir.path());
        assert!(
            asked.contains("--scope orchestration:operate --ttl 5m"),
            "{asked}"
        );
        assert!(asked.ends_with("auth session revoke new\n"), "{asked}");
        assert!(!dir.path().join(seat::LAUNCH).exists());
    }

    #[tokio::test]
    async fn a_launch_that_fails_ends_the_token_too() {
        let dir = tempfile::tempdir().unwrap();
        let t3 = pretend_t3(dir.path(), 0);
        let failed = with_launch_token(dir.path(), &t3, async |_| bail!("no chat")).await;
        assert!(failed.is_err());
        assert!(asked(dir.path()).ends_with("auth session revoke new\n"));
    }

    #[tokio::test]
    async fn a_token_that_cannot_be_revoked_is_said_with_the_command_that_does() {
        let dir = tempfile::tempdir().unwrap();
        let t3 = pretend_t3(dir.path(), 1);
        with_launch_token(dir.path(), &t3, async |_| Ok(()))
            .await
            .unwrap();
        let said = seat_move::said(dir.path());
        assert!(said.contains("`t3 auth session revoke new`"), "{said}");
        assert!(!said.contains("secret"), "{said}");
    }

    #[tokio::test]
    async fn a_session_a_dead_host_left_is_ended() {
        let dir = tempfile::tempdir().unwrap();
        let t3 = pretend_t3(dir.path(), 0);
        std::fs::write(dir.path().join(seat::LAUNCH), "left\n").unwrap();
        end_launch(dir.path(), &t3).await;
        assert_eq!(asked(dir.path()), "auth session revoke left\n");
        assert!(!dir.path().join(seat::LAUNCH).exists());
    }

    #[tokio::test]
    async fn every_move_has_its_own_starts_home() {
        let mut tries = Tries::default();
        let of = |t: &mut Tries, a: &str| t.next(a);
        for n in 1..=HOME_TRIES {
            assert_eq!(of(&mut tries, "one"), Some(n));
        }
        assert_eq!(of(&mut tries, "one"), None);
        assert_eq!(of(&mut tries, "two"), Some(1));

        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        *fake.list.lock().unwrap() = vec![json!({ "name": COORDINATOR, "pane_id": "w:2" })];
        while host.moving.home_tries.lock().unwrap().next("one").is_some() {}
        let back = At::Returning {
            place: place(),
            thread: None,
        };
        let seat = seat_at(dir.path(), back);
        std::fs::write(dir.path().join(seat::TOKEN), "t").unwrap();
        host.seat_step(&seat).await.unwrap();
        assert_eq!(host.moving.home_tries.lock().unwrap().next("one"), Some(1));
        assert_eq!(seat::read(dir.path()), Read::Missing);
        assert!(!dir.path().join(seat::TOKEN).exists(), "the token went");
    }

    /// Claude's prompt box with `typed` in it.
    fn prompt_box(typed: &str) -> String {
        let rule = "─".repeat(40);
        format!("{rule}\n❯ {typed}\n{rule}\n")
    }

    async fn pretend(dir: &Path) -> (Arc<crate::host::Host>, Arc<FakeHerdr>, Notes) {
        let screen = prompt_box("");
        let (host, fake, _) = fake_host(dir, "idle", "claude", (&screen, false)).await;
        let notes = Notes {
            attempt: "one".into(),
            pane: Some("w:1".into()),
            pane_server: Some(host.cfg.mux.agents().server().await.unwrap()),
            ..Notes::default()
        };
        fake.names
            .lock()
            .unwrap()
            .insert("w:1".into(), COORDINATOR.into());
        // Pid 1 is no pane's shell: nothing under it is taken for the pane's session.
        fake.shell_pids.lock().unwrap().insert("w:1".into(), 1);
        (host, fake, notes)
    }

    /// #2409: whether the old one would end for good is not known: it is not told to.
    #[tokio::test]
    async fn no_exit_is_typed_into_a_pane_whose_session_cannot_be_told() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, notes) = pretend(dir.path()).await;
        let seat = seat_at(dir.path(), At::Agreed(place()));
        seat_move::note(dir.path(), &notes).unwrap();
        *fake.info_fails.lock().unwrap() = true;
        host.end_old(&seat, "w:1").await.unwrap();
        assert!(fake.prompts.lock().unwrap().is_empty());
        assert_eq!(seat::read(dir.path()), Read::Missing, "given up");
    }

    #[tokio::test]
    async fn no_exit_is_typed_while_the_chat_would_find_no_guard() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, notes) = pretend(dir.path()).await;
        let seat = seat_at(dir.path(), At::Agreed(place()));
        seat_move::note(dir.path(), &notes).unwrap();
        let base = crate::tmpdir::base().unwrap();
        std::fs::create_dir_all(base.join("no-guard")).unwrap();
        host.end_old(&seat, "w:1").await.unwrap();
        assert!(fake.prompts.lock().unwrap().is_empty());
        assert_eq!(seat::read(dir.path()), Read::Missing, "given up");
    }

    #[tokio::test]
    async fn a_start_that_did_not_end_leaves_one_coordinator_or_none() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, notes) = pretend(dir.path()).await;
        let server = notes.pane_server.as_ref();
        let other = ServerId::other();
        let name = |n: &str| {
            fake.names.lock().unwrap().insert("w:1".into(), n.into());
        };
        name("");
        assert!(
            !host.settle("w:1", Some(&other)).await.unwrap(),
            "a stranger"
        );
        assert!(
            host.settle("w:1", server).await.unwrap(),
            "ours: named and kept"
        );
        let named = ("w:1".to_string(), COORDINATOR.to_string());
        assert_eq!(*fake.renames.lock().unwrap(), [named]);
        name("somebody");
        assert!(!host.settle("w:1", server).await.unwrap());
        assert!(fake.closed.lock().unwrap().is_empty());

        *fake.no_agent.lock().unwrap() = true;
        assert!(!host.settle("w:1", Some(&other)).await.unwrap());
        assert!(
            fake.closed.lock().unwrap().is_empty(),
            "a shell after a restart stays"
        );
        assert!(!host.settle("w:1", server).await.unwrap());
        assert_eq!(*fake.closed.lock().unwrap(), ["w:1"]);

        *fake.no_agent.lock().unwrap() = false;
        *fake.blind.lock().unwrap() = true;
        assert!(
            host.settle("w:1", server).await.is_err(),
            "not known: nothing is started"
        );
    }

    #[tokio::test]
    async fn only_the_coordinator_in_its_pane_is_taken_for_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, mut notes) = pretend(dir.path()).await;
        let seat = seat_at(dir.path(), At::Agreed(place()));
        let look = async |notes: &Notes| host.old_in(&seat, notes, "w:1", false).await;
        let settled = async |notes: &Notes| {
            look(notes).await;
            tokio::time::sleep(EMPTY_HOLDS * 2).await;
            look(notes).await
        };
        // A multiplexer that just restarted lists nobody; the pane itself says who is there.
        assert_eq!(look(&notes).await, Old::Resting);
        // Another agent in the pane is not the old one, and is sent nothing.
        fake.names
            .lock()
            .unwrap()
            .insert("w:1".into(), "somebody".into());
        assert_eq!(settled(&notes).await, Old::Gone);
        host.end_old(&seat, "w:1").await.unwrap();
        assert!(fake.prompts.lock().unwrap().is_empty());
        // One with no name under another server may be the old one, resumed.
        fake.names
            .lock()
            .unwrap()
            .insert("w:1".into(), String::new());
        notes.pane_server = Some(ServerId::other());
        assert_eq!(settled(&notes).await, Old::Unknown);
        // A shell in the pane after a restart: gone, and the pane is left open.
        *fake.no_agent.lock().unwrap() = true;
        assert_eq!(settled(&notes).await, Old::Gone);
        host.close_proved("w:1", notes.pane_server.as_ref())
            .await
            .unwrap();
        assert!(fake.closed.lock().unwrap().is_empty());
        // The restored pane that still carries the name is closed.
        *fake.no_agent.lock().unwrap() = false;
        *fake.left.lock().unwrap() = true;
        host.close_proved("w:1", notes.pane_server.as_ref())
            .await
            .unwrap();
        assert_eq!(*fake.closed.lock().unwrap(), ["w:1"]);
    }

    #[tokio::test]
    async fn no_exit_is_typed_behind_a_draft() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = pretend(dir.path()).await;
        let seat = seat_at(dir.path(), At::Agreed(place()));
        *fake.screen.lock().unwrap() = prompt_box("half a thought");
        let why = host.hold_exit("w:1", "claude").await.expect("held");
        assert!(why.contains("unsent draft"), "{why}");
        host.end_old(&seat, "w:1").await.unwrap();
        assert!(fake.prompts.lock().unwrap().is_empty());
        // The list of sessions has a prompt line too: it is named, not taken for a draft.
        let rule = "─".repeat(40);
        *fake.screen.lock().unwrap() = format!(
            "  Working\n{rule}\n❯ describe a task for a new session\n{rule}\n  ? for shortcuts"
        );
        let why = host.hold_exit("w:1", "claude").await.expect("held");
        assert!(why.contains("list of sessions"), "{why}");
        host.end_old(&seat, "w:1").await.unwrap();
        assert!(fake.prompts.lock().unwrap().is_empty());
        // #2822: nor behind the left-over of a terminal's answer that stays in the box.
        *fake.screen.lock().unwrap() = prompt_box("8;3R");
        *fake.deaf.lock().unwrap() = true;
        host.end_old(&seat, "w:1").await.unwrap();
        assert!(fake.prompts.lock().unwrap().is_empty());
        assert_eq!(fake.keys.lock().unwrap().len(), 1, "one try to clear it");
        *fake.screen.lock().unwrap() = prompt_box("");
        assert_eq!(host.hold_exit("w:1", "claude").await, None);
    }

    #[tokio::test]
    async fn the_end_of_one_move_takes_nothing_of_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = pretend(dir.path()).await;
        let old = seat_at(dir.path(), At::Agreed(place()));
        let next = Seat {
            attempt: "two".into(),
            ..old.clone()
        };
        seat::write(dir.path(), &next).unwrap();
        std::fs::write(dir.path().join(seat::TOKEN), "t").unwrap();
        host.finish(&old).await.unwrap();
        assert_eq!(seat::read(dir.path()), Read::Seat(next));
        assert!(dir.path().join(seat::TOKEN).exists());
    }

    #[tokio::test]
    async fn an_exit_that_was_not_taken_ends_the_wait() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, mut notes) = pretend(dir.path()).await;
        let seat = seat_at(dir.path(), At::Agreed(place()));
        notes.asked = true;
        let leaving = async || host.seat_facts(&seat, Some(&notes)).await.leaving;
        assert_eq!(
            leaving().await,
            Leaving::Asked,
            "it may still be on its way out"
        );
        tokio::time::sleep(IGNORED_AFTER * 2).await;
        assert_eq!(leaving().await, Leaving::Stays);
        fake.set("working").await;
        assert_eq!(leaving().await, Leaving::Asked, "at work again: watched");
    }

    #[tokio::test]
    async fn a_failed_exit_call_does_not_give_the_move_up() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, notes) = pretend(dir.path()).await;
        let seat = seat_at(dir.path(), At::Agreed(place()));
        seat_move::note(dir.path(), &notes).unwrap();
        // The line is taken and the call fails; the old one leaves all the same.
        *fake.refuse.lock().unwrap() = true;
        let sent = host.end_old(&seat, "w:1");
        let leaves = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            *fake.left.lock().unwrap() = true;
        };
        let (done, ()) = tokio::join!(sent, leaves);
        done.unwrap();
        assert!(seat_move::noted(dir.path()).unwrap().asked, "it was sent");
        assert_eq!(
            seat::read(dir.path()),
            Read::Seat(seat.clone()),
            "not given up"
        );
        host.seat_step(&seat).await.unwrap();
        tokio::time::sleep(EMPTY_HOLDS * 2).await;
        host.seat_step(&seat).await.unwrap();
        let Read::Seat(now) = seat::read(dir.path()) else {
            panic!("the move goes on");
        };
        assert_eq!(now.at, At::OldEnded(place()));
    }

    /// The old coordinator's identity, its pane's process gone; with `runs_on`, its
    /// conversation is in a turn in the background, under a process that runs: this test's own.
    fn old_session(dir: &Path, runs_on: bool) -> crate::ended::Held {
        let folder = dir.join("claude");
        let write = |at: &str, value: Value| {
            let file = folder.join(at);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, value.to_string()).unwrap();
        };
        let (old, moved) = (
            "09b7b907-ad5f-48ee-b608-fda335ae8dca",
            "b7dcd047-df20-4cf6-ac95-e3e0b2fccd70",
        );
        if runs_on {
            let (pid, now) = (std::process::id(), chrono::Utc::now().timestamp_millis());
            write(
                &format!("sessions/{pid}.json"),
                json!({ "pid": pid, "sessionId": moved, "startedAt": now, "kind": "bg",
                    "status": "busy", "jobId": "b7dcd047" }),
            );
            write(
                "jobs/b7dcd047/state.json",
                json!({ "sessionId": moved, "movedFromSessionId": old }),
            );
        }
        crate::ended::Held {
            kind: "claude".into(),
            // No such process.
            pid: u32::MAX - 1,
            started: chrono::Utc::now(),
            session: old.into(),
            folder: folder.clone(),
            folder_set: None,
            program: folder.join("claude"),
            sees_shells: true,
            marks: Default::default(),
        }
    }

    /// #2828: an earlier coordinator that may still run refuses the move, and nothing changes.
    #[tokio::test]
    async fn a_move_ends_nobody_while_an_earlier_coordinator_may_still_run() {
        use crate::ended::unproved;
        for runs_on in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (host, fake, notes) = pretend(dir.path()).await;
            let seat = seat_at(dir.path(), At::Agreed(place()));
            seat_move::note(dir.path(), &notes).unwrap();
            unproved::add(dir.path(), &old_session(dir.path(), runs_on)).unwrap();
            let sent = host.end_old(&seat, "w:1");
            let leaves = async {
                tokio::time::sleep(Duration::from_millis(300)).await;
                *fake.left.lock().unwrap() = true;
            };
            tokio::join!(sent, leaves).0.unwrap();
            let log = seat_move::said(dir.path());
            if !runs_on {
                assert_eq!(fake.prompts.lock().unwrap().len(), 1, "ended: {log}");
                continue;
            }
            assert!(fake.prompts.lock().unwrap().is_empty(), "no /exit: {log}");
            assert!(fake.closed.lock().unwrap().is_empty());
            assert_eq!(seat::read(dir.path()), Read::Missing, "given up");
            let what = unproved::blocks_beside(dir.path(), None).unwrap();
            assert_eq!(log, format!("{}\n", seat_move::not_moved(&what)));
            assert!(unproved::refusal(dir.path()).is_some(), "the note stays");
        }
    }

    /// A process in the pane `w:1` that holds a session, with what the list notes of it.
    struct Sitting(std::process::Child, crate::ended::Held);

    impl Drop for Sitting {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    async fn sitting(dir: &Path, fake: &FakeHerdr, runs_on: bool) -> Sitting {
        // The folder first, with what of it runs in the background.
        let folder = old_session(dir, runs_on).folder;
        std::fs::create_dir_all(folder.join("sessions")).unwrap();
        if runs_on {
            // At rest, and as the program's daemon lists what it moved there.
            let (me, now) = (std::process::id(), chrono::Utc::now().timestamp_millis());
            let moved = "b7dcd047-df20-4cf6-ac95-e3e0b2fccd70";
            let from = "/h/.claude/projects/-w/09b7b907-ad5f-48ee-b608-fda335ae8dca.jsonl";
            let roster = json!({ "proto": 1, "workers": { "b7dcd047": { "sessionId": moved,
                "replPid": me, "startedAt": now, "dispatch": { "source": "slash",
                "launch": { "sessionId": from, "fork": true } } } } });
            let live = json!({ "pid": me, "sessionId": moved, "startedAt": now, "kind": "bg",
                "status": "idle", "jobId": "b7dcd047" });
            std::fs::create_dir_all(folder.join("daemon")).unwrap();
            std::fs::write(folder.join("daemon/roster.json"), roster.to_string()).unwrap();
            std::fs::write(folder.join(format!("sessions/{me}.json")), live.to_string()).unwrap();
        }
        let child = std::process::Command::new("sleep")
            .arg("60")
            .env("CLAUDE_CONFIG_DIR", &folder)
            .spawn()
            .unwrap();
        let pid = child.id();
        let record = json!({ "pid": pid, "sessionId": "09b7b907-ad5f-48ee-b608-fda335ae8dca",
            "startedAt": chrono::Utc::now().timestamp_millis(), "kind": "interactive",
            "status": "idle" });
        std::fs::write(
            folder.join(format!("sessions/{pid}.json")),
            record.to_string(),
        )
        .unwrap();
        // A child's environment reads empty for a moment after its spawn.
        let mut held = None;
        for _ in 0..500 {
            held = crate::ended::held_of(pid).unwrap();
            if held.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        fake.shell_pids
            .lock()
            .unwrap()
            .insert("w:1".into(), pid.into());
        Sitting(child, held.expect("the pane tells its session"))
    }

    /// #2828: the list may hold the very coordinator that is moved, also where its conversation
    /// went to the background: its own note is not in its way.
    #[tokio::test]
    async fn the_coordinator_that_sits_does_not_refuse_its_own_move() {
        for runs_on in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (host, fake, notes) = pretend(dir.path()).await;
            let seat = seat_at(dir.path(), At::Agreed(place()));
            seat_move::note(dir.path(), &notes).unwrap();
            let sits = sitting(dir.path(), &fake, runs_on).await;
            crate::ended::unproved::add(dir.path(), &sits.1).unwrap();
            let refused = crate::ended::unproved::refusal(dir.path());
            assert_eq!(refused.is_some(), runs_on, "{refused:?}");
            let sent = host.end_old(&seat, "w:1");
            let leaves = async {
                tokio::time::sleep(Duration::from_millis(300)).await;
                *fake.left.lock().unwrap() = true;
            };
            tokio::join!(sent, leaves).0.unwrap();
            let log = seat_move::said(dir.path());
            assert!(!log.contains("is not moved"), "{log}");
            match runs_on {
                false => assert_eq!(fake.prompts.lock().unwrap().len(), 1, "{log}"),
                // It got as far as ending that one, which this pretend program cannot.
                true => assert!(log.contains("it runs in the background"), "{log}"),
            }
        }
    }

    /// #2828: a host that died after `/exit` goes on, with the old one on the list.
    #[tokio::test]
    async fn a_move_that_was_broken_off_is_not_locked_out_by_its_own_note() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, mut notes) = pretend(dir.path()).await;
        let seat = seat_at(dir.path(), At::Agreed(place()));
        let old = old_session(dir.path(), false);
        crate::ended::unproved::add(dir.path(), &old).unwrap();
        notes.asked = true;
        notes.old = Some(old);
        seat_move::note(dir.path(), &notes).unwrap();
        *fake.left.lock().unwrap() = true;
        host.seat_step(&seat).await.unwrap();
        tokio::time::sleep(EMPTY_HOLDS * 2).await;
        host.seat_step(&seat).await.unwrap();
        let Read::Seat(now) = seat::read(dir.path()) else {
            panic!("the move goes on");
        };
        assert_eq!(now.at, At::OldEnded(place()));
        // On: past the gate, as far as this pretend host has what it takes.
        let on = host.start_chat(&now, &notes).await.unwrap_err();
        assert!(format!("{on:#}").contains("t3"), "{on:#}");
        // And back: the start at home passes the same list.
        host.return_home(&now, "no chat", None).unwrap();
        seat::refuse_start_by_command(dir.path(), Some("one")).unwrap();
    }

    /// #2828: one noted after `/exit` is as much in the way as one before it.
    #[tokio::test]
    async fn no_chat_starts_beside_one_noted_after_the_old_one_ended() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, notes) = pretend(dir.path()).await;
        let seat = seat_at(dir.path(), At::OldEnded(place()));
        crate::ended::unproved::add(dir.path(), &old_session(dir.path(), true)).unwrap();
        host.start_chat(&seat, &notes).await.unwrap();
        assert_eq!(seat::read(dir.path()), Read::Missing, "given up");
        let log = seat_move::said(dir.path());
        assert!(log.contains(seat_move::NO_COORDINATOR), "{log}");
        assert!(log.contains(crate::ended::unproved::FORGET), "{log}");
    }

    /// #2409: a session that begins after `old_ended` starts no chat.
    #[tokio::test]
    async fn the_old_session_is_asked_after_once_more_before_the_chat_starts() {
        for runs_on in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (host, _, mut notes) = pretend(dir.path()).await;
            let seat = seat_at(dir.path(), At::OldEnded(place()));
            notes.old = Some(old_session(dir.path(), runs_on));
            let done = host.start_chat(&seat, &notes).await;
            let log = seat_move::said(dir.path());
            match runs_on {
                true => {
                    done.unwrap();
                    assert_eq!(seat::read(dir.path()), Read::Missing, "given up");
                    assert!(log.contains("runs again"), "{log}");
                    assert!(log.contains(seat_move::NO_COORDINATOR), "{log}");
                }
                // The start goes on, as far as this pretend host has what it takes.
                false => assert!(!log.contains("runs again"), "{log}"),
            }
        }
    }

    /// #2409: the pane at its shell, the session alive in the background: no chat starts.
    #[tokio::test]
    async fn no_chat_starts_while_the_old_session_runs_behind_an_empty_pane() {
        for runs_on in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (host, fake, mut notes) = pretend(dir.path()).await;
            let seat = seat_at(dir.path(), At::Agreed(place()));
            notes.asked = true;
            notes.old = Some(old_session(dir.path(), runs_on));
            seat_move::note(dir.path(), &notes).unwrap();
            *fake.left.lock().unwrap() = true;
            host.seat_step(&seat).await.unwrap();
            tokio::time::sleep(EMPTY_HOLDS * 2).await;
            host.seat_step(&seat).await.unwrap();
            let now = seat::read(dir.path());
            match runs_on {
                true => {
                    assert_eq!(now, Read::Missing, "given up");
                    let log =
                        std::fs::read_to_string(dir.path().join("coordinator-move.log")).unwrap();
                    assert!(log.contains("may still run"), "{log}");
                    assert!(log.contains(seat_move::NO_COORDINATOR), "{log}");
                    // No bare start command: the old one may run beside what it starts.
                    assert!(log.contains("look first with: claude agents"), "{log}");
                    // Kept, so that no later start runs beside it.
                    let why = crate::ended::unproved::refusal(dir.path()).unwrap();
                    assert!(why.contains("no second coordinator is started"), "{why}");
                }
                false => {
                    let Read::Seat(now) = now else {
                        panic!("the move goes on: {now:?}");
                    };
                    assert_eq!(now.at, At::OldEnded(place()));
                }
            }
        }
    }

    #[test]
    fn a_launch_that_cannot_be_noted_is_said_and_no_more() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("coordinator-launched.json")).unwrap();
        super::note_launch(dir.path(), "a", "mcp:chat");
        let log = seat_move::said(dir.path());
        assert!(log.contains("is not written down"), "{log}");
    }

    /// #2707: no event announces a chat, so the host is told to read its panes at once.
    #[tokio::test]
    async fn a_seated_chat_is_looked_for_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let starting = At::Starting {
            place: place(),
            word: "w".into(),
        };
        let seat = seat_at(dir.path(), starting);
        let claim = json!({ "attempt": seat.attempt, "thread": "t" });
        std::fs::write(dir.path().join("coordinator-claim.json"), claim.to_string()).unwrap();
        host.seat_chat(&seat, "t".into()).unwrap();
        let told = tokio::time::timeout(Duration::from_secs(1), host.moving.seated.notified());
        told.await.expect("told");
    }

    #[tokio::test]
    async fn a_claim_taken_back_seats_no_chat() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let starting = At::Starting {
            place: place(),
            word: "w".into(),
        };
        let seat = seat_at(dir.path(), starting);
        host.seat_chat(&seat, "t".into()).unwrap();
        assert_eq!(seat::read(dir.path()), Read::Seat(seat));
    }
}
