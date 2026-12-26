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
use crate::mux::{Mux, herdr_call, mux_gone, running_agent};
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
    home_empty: Held,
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
            Step::Abort(why) => self.abort_move(seat, &why).await,
            Step::EndOld => {
                let pane = notes
                    .and_then(|n| n.pane)
                    .context("no pane is noted for the old coordinator")?;
                say(data, "the coordinator is at rest: asking it to /exit");
                let sock = self.cfg.mux.agents();
                seat_move::update(data, &seat.attempt, |n| n.asked = true)?;
                if let Err(e) = crate::rotate::ask_exit(sock, &pane).await {
                    let why = format!("the coordinator would not end: {e:#}");
                    return self.abort_move(seat, &why).await;
                }
                if let Err(e) = crate::rotate::await_exit(sock, &pane).await {
                    say(
                        data,
                        &format!(
                            "the coordinator has not left yet ({e:#}): watching it; \
                             `agent-fleet coordinator move --to herdr` gives the move up"
                        ),
                    );
                }
                Ok(())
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
            Step::Seated(thread) => self.seat_chat(seat, thread),
            Step::Return(why) => {
                let thread = seat::claimed(data, &seat.attempt);
                self.return_home(seat, &why, thread)
            }
            Step::StartHome => self.start_home(seat).await,
            Step::Done => {
                *self.moving.home_tries.lock().unwrap() = Tries::default();
                self.end_session_of_move(data).await;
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
        let listed_named = agents.is_some_and(|all| all.iter().any(|a| named(&a)));
        let old = match notes.and_then(|n| n.pane.as_deref()) {
            Some(pane) if matches!(seat.at, At::Agreed(_)) => {
                self.old_in(seat, pane, listed_named).await
            }
            _ => Old::Unknown,
        };
        let asked = notes.filter(|n| n.asked && matches!(seat.at, At::Agreed(_)));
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

    /// The old coordinator, asked of its own pane: a list may not name it yet.
    async fn old_in(&self, seat: &Seat, pane: &str, listed_named: bool) -> Old {
        let asked = herdr_call(
            self.cfg.mux.agents(),
            "agent.get",
            json!({ "target": pane }),
        )
        .await;
        let empty = match &asked {
            Ok(got) => got.get("agent").is_some() && running_agent(got).is_none(),
            Err(e) => {
                format!("{e:#}").contains("agent_not_found")
                    || mux_gone(e, &["pane_not_found", "terminal_not_found"])
            }
        };
        // Named elsewhere: there is one, wherever it is now.
        let gone = empty && !listed_named;
        if held(&self.moving.old_empty, &seat.attempt, gone, EMPTY_HOLDS) {
            return Old::Gone;
        }
        match asked {
            Ok(got) if running_agent(&got).is_some() => {
                match got["agent"]["agent_status"].as_str() {
                    Some("idle" | "done") => Old::Resting,
                    _ => Old::Working,
                }
            }
            _ => Old::Unknown,
        }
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

    /// Ends the token the host read the chat with. A failure is said, and stops nothing: the
    /// files go either way.
    async fn end_session_of_move(&self, data: &Path) {
        let Ok(id) = std::fs::read_to_string(data.join(seat::SESSION)) else {
            return;
        };
        let Mux::Joined(joined) = &self.cfg.mux else {
            return;
        };
        let revoked = match joined.t3_program() {
            Some(t3) => revoke(&t3, id.trim()).await,
            None => Err(anyhow!("no `t3` program")),
        };
        if let Err(e) = revoked {
            say(
                data,
                &format!(
                    "the host's T3 Code token was not ended ({e:#}): `t3 auth session revoke {}`",
                    id.trim()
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
        self.move_to(seat, At::Home)?;
        say(
            &self.cfg.data_dir,
            &format!("given up, the coordinator stays where it was: {why}"),
        );
        self.end_session_of_move(&self.cfg.data_dir).await;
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
        let data = &self.cfg.data_dir;
        // A start cut off before it was seen to the end: one coordinator or none first.
        let left = seat_move::noted(data)
            .filter(|n| n.attempt == seat.attempt)
            .and_then(|n| n.home_pane);
        if let Some(pane) = left {
            let kept = self.settle(&pane).await?;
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

    /// After a start that did not end well: an agent in `pane` is the coordinator, named and
    /// kept (`true`); a pane with none is closed. An agent of another name is left alone.
    async fn settle(&self, pane: &str) -> Result<bool> {
        let sock = self.cfg.mux.agents();
        match herdr_call(sock, "agent.get", json!({ "target": pane })).await {
            Ok(got) if running_agent(&got).is_some() => match got["agent"]["name"].as_str() {
                Some(COORDINATOR) => Ok(true),
                Some(other) if !other.is_empty() => Ok(false),
                _ => {
                    let named = json!({ "target": pane, "name": COORDINATOR });
                    herdr_call(sock, "agent.rename", named)
                        .await
                        .with_context(|| format!("name the coordinator in {pane}"))?;
                    Ok(true)
                }
            },
            Err(e) if mux_gone(&e, &["pane_not_found", "terminal_not_found"]) => Ok(false),
            Err(e) if !format!("{e:#}").contains("agent_not_found") => {
                Err(e.context(format!("look at {pane}")))
            }
            _ => {
                self.close_pane(pane).await?;
                Ok(false)
            }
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
        seat_move::update(data, &seat.attempt, |n| n.home_pane = noted)?;
        let started = self.type_start(program, pane, &folder, socket).await;
        if let Err(e) = started {
            // Whatever the start left is seen to before another one is made.
            let kept = self.settle(pane).await?;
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

async fn revoke(t3: &PathBuf, id: &str) -> Result<()> {
    let mut command = tokio::process::Command::new(t3);
    command
        .args(["auth", "session", "revoke", id])
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(START_LIMIT, command.output())
        .await
        .map_err(|_| anyhow!("`t3 auth session revoke` did not end"))??;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::fake_host;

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

    #[tokio::test]
    async fn a_start_that_did_not_end_leaves_one_coordinator_or_none() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        fake.names
            .lock()
            .unwrap()
            .insert("w:1".into(), String::new());
        assert!(host.settle("w:1").await.unwrap(), "an agent is there: kept");
        let named = ("w:1".to_string(), COORDINATOR.to_string());
        assert_eq!(*fake.renames.lock().unwrap(), [named]);
        assert!(fake.closed.lock().unwrap().is_empty());

        *fake.left.lock().unwrap() = true;
        assert!(!host.settle("w:1").await.unwrap());
        assert_eq!(*fake.closed.lock().unwrap(), ["w:1"]);

        *fake.left.lock().unwrap() = false;
        *fake.blind.lock().unwrap() = true;
        assert!(
            host.settle("w:1").await.is_err(),
            "not known: nothing else is started"
        );
    }

    #[tokio::test]
    async fn the_old_one_is_gone_only_when_its_pane_stays_empty() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let seat = seat_at(dir.path(), At::Agreed(place()));
        // A multiplexer that just restarted lists nobody; the pane itself says who is there.
        assert_eq!(host.old_in(&seat, "w:1", false).await, Old::Resting);
        *fake.left.lock().unwrap() = true;
        assert_eq!(host.old_in(&seat, "w:1", false).await, Old::Unknown);
        tokio::time::sleep(EMPTY_HOLDS * 2).await;
        assert_eq!(
            host.old_in(&seat, "w:1", true).await,
            Old::Unknown,
            "named elsewhere"
        );
        assert_eq!(host.old_in(&seat, "w:1", false).await, Old::Unknown);
        tokio::time::sleep(EMPTY_HOLDS * 2).await;
        assert_eq!(host.old_in(&seat, "w:1", false).await, Old::Gone);
    }

    #[tokio::test]
    async fn an_exit_that_was_not_taken_ends_the_wait() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let seat = seat_at(dir.path(), At::Agreed(place()));
        let notes = Notes {
            attempt: seat.attempt.clone(),
            pane: Some("w:1".into()),
            asked: true,
            ..Notes::default()
        };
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
