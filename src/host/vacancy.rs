//! While no coordinator runs (#3163): the look, each minute, whether a new one may start now, the
//! start in a workspace of its own, and the operator's one card. The state is
//! `rotate::Rotation::Vacant`; only a coordinator that is up ends it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::json;

use super::Host;
use super::restart::name_held_by;
use crate::ended::{self, Answer};
use crate::event::{COORDINATOR, Known, Level};
use crate::mux::{herdr_call, mux_gone};
use crate::pane_shell::{program_missing, shell_alone};
use crate::rotate::{self, Made, Rotation, RotationEvent as Move, Step, Vacancy};
use crate::seat::{MayStart, may_start_coordinator};
use crate::state::State;

mod card;
pub(super) use card::is_ours;

/// The longest one try takes. A start that never answers ends here, back in the vacancy.
const TRY_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 8 * 60 });
/// How long the note of a start by hand counts: the hub hears of it only in its first turn.
const BY_HAND: TimeDelta = TimeDelta::minutes(5);
/// Between two looks at whether the new one is on the record.
const RECORD_POLL: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 5_000 });
/// How long the new one must stay on the record: one that is refused its sign-in or an option may
/// be there for some seconds.
const STAYS: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 30_000 });
/// The longest one look takes.
const LOOK_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 45 });
/// What herdr is given to see the new program.
const START_MS: u64 = 120_000;
const UNPROVED: &str = "the old one may still run somewhere, and two must never run";
const MUTE: &str = "the terminal program does not say what runs in the old coordinator's pane";

/// What a look found.
enum Found {
    /// Another session is the coordinator: the vacancy is over.
    Up(String),
    /// The old session is back in its pane.
    OldBack,
    /// Nothing is started, because of this: for a person, and for the log.
    Stands(&'static str, String),
    /// Nothing to do or to say yet.
    Wait,
    /// The program moved the old session on: it is ended by the rotation's own rules.
    Moved(Box<ended::Held>),
    Go,
}

/// A program that herdr shows, started in a try.
struct Up {
    pane: String,
    kind: String,
    args: Vec<String>,
    folder: PathBuf,
}

/// What a pane holds, as herdr says.
enum Holds {
    Agent(Option<String>),
    Shell,
    /// There is no such pane. That alone says nothing of the program that was in it.
    Gone,
    Unknown(String),
}

fn letters(reason: &str) -> String {
    reason.chars().filter(|c| !c.is_ascii_digit()).collect()
}

/// The coordinators up by the hub's state, but for `lost`, `(agent, session)`: its end may never
/// have been written, so its records and its pane say whether it runs.
fn roots<'a>(s: &'a State, lost: Option<(&str, &str)>) -> Vec<&'a str> {
    s.roles
        .iter()
        .filter(|(id, r)| r.level == Level::RootCoordinator && s.agents.contains_key(id))
        .map(|(id, _)| id.as_str())
        .filter(|id| {
            lost.is_none_or(|(agent, session)| {
                *id != agent || s.session_of(id).as_deref() != Some(session)
            })
        })
        .collect()
}

/// The host of `root`, when nothing is heard of it: whether its coordinator runs is not known.
fn silent<'a>(s: &'a State, root: &str, now: DateTime<Utc>) -> Option<&'a str> {
    let host = s.agents.get(root)?.host.as_str();
    let last = s.hosts.get(host)?.ts;
    (now - last > crate::state::HOST_DOWN_AFTER).then_some(host)
}

/// The handover as the new session gets it, hours later perhaps.
fn aged(handover: &str, since: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let minutes = (now - since).num_minutes();
    let old = match handover.trim() {
        "" => "There is no handover: the old session left none that can be read.",
        text => text,
    };
    format!(
        "Note of the fleet: the old session ended at {} and nobody was the coordinator for {} h \
         {} min since. What follows was written before that; look at what happened meanwhile.\n\n\
         {old}",
        since.format("%-d %b %H:%M UTC"),
        minutes / 60,
        minutes % 60,
    )
}

/// Why what was started in the closed pane `pane` may still run, if it may: one of `programs` was
/// started in it, or began after `since` and cannot be asked. A hidden environment reads as one
/// with no variable in it. One of another user (`theirs`) is none of the host's.
fn outlived(
    (pane, session): (&str, &str),
    since: DateTime<Utc>,
    programs: impl IntoIterator<Item = u32>,
    theirs: impl Fn(u32) -> bool,
    environ: impl Fn(u32) -> Option<Vec<u8>>,
    started: impl Fn(u32) -> Option<DateTime<Utc>>,
) -> Option<String> {
    let mut ours = programs.into_iter().filter(|pid| !theirs(*pid));
    ours.find_map(|pid| match environ(pid).filter(|env| env.contains(&b'=')) {
        Some(env) => ended::of_herdr_pane(&env, pane, session)
            .then(|| format!("process {pid} was started there and still runs")),
        None => started(pid)
            .is_some_and(|at| at > since)
            .then(|| format!("process {pid} does not tell where it was started")),
    })
}

impl Host {
    async fn vacancy_move(&self, dir: &Path, step: Move) -> Option<Rotation> {
        match rotate::update_rotation(dir, &step).await {
            Ok(now) => Some(now),
            Err(e) => {
                eprintln!("agent-fleet host: no coordinator: {e:#}");
                None
            }
        }
    }

    async fn pane_holds(&self, pane: &str) -> Holds {
        match herdr_call(&self.cfg.mux, "agent.get", json!({ "target": pane })).await {
            Ok(got) if got.get("agent").is_none() => {
                Holds::Unknown("herdr describes it without its agent".into())
            }
            Ok(got) if crate::mux::running_agent(&got).is_some() => {
                Holds::Agent(got["agent"]["name"].as_str().map(str::to_string))
            }
            Ok(_) => Holds::Shell,
            Err(e) if mux_gone(&e, &["agent_not_found"]) => self.pane_without_agent(pane).await,
            Err(e) if mux_gone(&e, &["pane_not_found", "terminal_not_found"]) => Holds::Gone,
            Err(e) => Holds::Unknown(format!("{e:#}")),
        }
    }

    /// herdr says `agent_not_found` of a shell, of a pane that is closed, and by its old id of one
    /// that was moved to another workspace. `pane.get` follows a moved one and names its program.
    async fn pane_without_agent(&self, pane: &str) -> Holds {
        match herdr_call(&self.cfg.mux, "pane.get", json!({ "pane_id": pane })).await {
            Ok(got) if got["pane"]["agent"].is_string() => Holds::Agent(None),
            Ok(got) if got["pane"].is_object() => Holds::Shell,
            Ok(_) => Holds::Unknown("herdr does not describe the pane".into()),
            Err(e) if mux_gone(&e, &["pane_not_found"]) => Holds::Gone,
            Err(e) => Holds::Unknown(format!("{e:#}")),
        }
    }

    /// One look of the minute's pass at a file that says that there is no coordinator.
    pub(super) async fn vacancy_look(self: &Arc<Self>, dir: &Path, local: Rotation) {
        // Held while a try of this process runs, also when it panics: only then is one under way.
        let Ok(one) = self.vacancy_try.clone().try_lock_owned() else {
            return;
        };
        let Some(Rotation::Vacant {
            attempt,
            session,
            vacancy,
        }) = self.vacancy_of(dir, local).await
        else {
            return;
        };
        let look = self.vacancy_found(&vacancy, &session, false);
        // No test is about this limit, and a slow machine alone must not reach it there.
        let limit = if cfg!(test) {
            Duration::MAX
        } else {
            LOOK_LIMIT
        };
        let found = tokio::time::timeout(limit, look)
            .await
            .unwrap_or_else(|_| Found::Stands(MUTE, "the look got no answer in time".into()));
        match found {
            Found::Wait => {}
            Found::Up(session) => {
                if self
                    .vacancy_move(dir, Move::NewIncarnation { session })
                    .await
                    .is_some()
                {
                    eprintln!("agent-fleet host: a coordinator is up again");
                }
            }
            Found::OldBack => {
                let at = Utc::now();
                let back = Move::OldBack {
                    attempt,
                    session,
                    at,
                };
                self.vacancy_move(dir, back).await;
            }
            // Not for a number alone: an error may carry another one each minute.
            Found::Stands(words, reason) if letters(&reason) != letters(&vacancy.reason) => {
                eprintln!("agent-fleet host: no coordinator is started: {reason}");
                let held = Move::Held {
                    attempt,
                    session,
                    reason,
                    words: Some(words.into()),
                };
                self.vacancy_move(dir, held).await;
            }
            Found::Stands(..) => {}
            // It may be in a turn, which is waited for: beside the pass.
            Found::Moved(held) => {
                tokio::spawn(async move {
                    let _one = one;
                    if let Err(e) = rotate::end_left(&held).await {
                        eprintln!("agent-fleet host: no coordinator is started: {e:#}");
                    }
                });
            }
            Found::Go => {
                let pid = std::process::id();
                let again = Move::Again {
                    attempt: attempt + 1,
                    session: session.clone(),
                    pid,
                    pid_started: rotate::process_started(pid),
                    started: Utc::now(),
                };
                if self.vacancy_move(dir, again).await.is_none() {
                    return;
                }
                let (host, dir) = (self.clone(), dir.to_path_buf());
                tokio::spawn(async move {
                    let _one = one;
                    host.vacancy_try(&dir, attempt + 1, &session, &vacancy)
                        .await;
                });
            }
        }
    }

    /// The vacancy in the file, once a try whose process is gone is booked and the file of a
    /// program from before `Vacant` is taken over. `None`: there is none to look at now.
    async fn vacancy_of(&self, dir: &Path, local: Rotation) -> Option<Rotation> {
        match local {
            Rotation::Vacant { .. } => Some(local),
            // No try of this process runs, or the look had not come here.
            Rotation::Rotating {
                attempt,
                session,
                pid,
                pid_started,
                started,
                again: Some(_),
                ..
            } => {
                if pid != std::process::id()
                    && rotate::rotation_holder_alive(pid, pid_started, started)
                {
                    return None;
                }
                let gone = Move::ChildGone {
                    attempt,
                    session,
                    reason: "the start of a new one was cut off".into(),
                    at_shell: true,
                    at: Utc::now(),
                };
                self.vacancy_move(dir, gone).await
            }
            Rotation::Failed {
                attempt,
                session,
                reason,
                at_shell: true,
                at,
            } => {
                let up = self.replica.lock().unwrap().event(&session);
                let up = up.ok().flatten()?;
                let crate::event::Body::Known(Known::AgentUp(up)) = up.body else {
                    return None;
                };
                let pane = up.pane.filter(|_| up.host == self.cfg.host)?;
                let vacancy = Box::new(Vacancy {
                    agent: up.agent,
                    pane,
                    since: at,
                    reason,
                    words: None,
                    handover: String::new(),
                    tries: 0,
                    next: None,
                    old: None,
                    made: None,
                });
                let adopt = Move::Adopt {
                    attempt,
                    session,
                    vacancy,
                };
                self.vacancy_move(dir, adopt).await
            }
            _ => None,
        }
    }

    /// Whether a new coordinator may start now. `own`: asked by the try itself, right before the
    /// start, of everything but its own pane and its own turn.
    async fn vacancy_found(&self, v: &Vacancy, session: &str, own: bool) -> Found {
        // A root elsewhere is known only from the hub.
        if !self.following_hub() {
            return Found::Wait;
        }
        let Ok(view) = self.view() else {
            return Found::Wait;
        };
        let (s, now) = (&view.state, Utc::now());
        let up = roots(s, Some((&v.agent, session)));
        let heard = |root: &&&str| silent(s, root, now).is_none_or(|h| h == self.cfg.host);
        if let Some(root) = up.iter().find(heard).or(up.first()) {
            if !heard(&root) {
                return Found::Stands(
                    "another computer's coordinator may still run, and nothing is heard of that computer",
                    format!(
                        "{root} is on the fleet's record as up, and nothing is heard of its computer"
                    ),
                );
            }
            let here = s.agents.get(root).filter(|a| a.host == self.cfg.host);
            if let Some(pane) = here.and_then(|a| a.pane.as_deref())
                && !matches!(self.pane_holds(pane).await, Holds::Agent(_))
            {
                return Found::Stands(
                    "the fleet's record says that one is up, and it is not seen in its pane",
                    format!(
                        "{root} is on the fleet's record as up, and herdr does not show it in {pane}"
                    ),
                );
            }
            return match s.session_of(root) {
                Some(up) => Found::Up(up),
                None => Found::Wait,
            };
        }
        if let Some(why) = s.second_root(&self.cfg.host, now, None) {
            return Found::Stands(
                "another computer has a coordinator, or is starting one",
                why,
            );
        }
        let asked = s
            .spawns
            .values()
            .any(|sp| sp.request.level == Some(Level::RootCoordinator) && s.spawn_pending(sp, now));
        if asked || self.comeback_starting(&v.agent) || self.started_by_hand(v, now) {
            return Found::Stands(
                "another start of one is under way",
                "another start of a coordinator is under way".into(),
            );
        }
        let name = crate::agent_id::short(&v.agent);
        let holds = self.pane_holds(&v.pane).await;
        let gone = matches!(holds, Holds::Gone);
        match holds {
            Holds::Shell | Holds::Gone => {}
            Holds::Agent(Some(n)) if n == name => {
                let same = s.session_of(&v.agent).as_deref() == Some(session);
                return match same {
                    true => Found::OldBack,
                    false => Found::Stands(
                        "one was just seen in the old pane, and is not on the fleet's record yet",
                        format!(
                            "herdr shows {name} in {}, and it is not on the fleet's record yet",
                            v.pane
                        ),
                    ),
                };
            }
            Holds::Agent(_) => {
                return Found::Stands(
                    "another program runs in the old coordinator's pane",
                    format!("another program runs in its pane {}", v.pane),
                );
            }
            Holds::Unknown(e) => {
                return Found::Stands(MUTE, format!("what {} holds cannot be read: {e}", v.pane));
            }
        }
        if let Some(old) = &v.old {
            // Nobody sees a closed pane back at its shell: the process itself is asked for then.
            match ended::ask(old, !gone) {
                Answer::Ended => {}
                Answer::Still { pane: true, .. } => {
                    return Found::Stands(
                        UNPROVED,
                        format!(
                            "its pane {} is closed, and the old session's process {} still runs",
                            v.pane, old.pid
                        ),
                    );
                }
                Answer::Unknown(why) => {
                    return Found::Stands(
                        UNPROVED,
                        format!("whether the old session ended cannot be told: {why}"),
                    );
                }
                Answer::Still { elsewhere, .. } if elsewhere.iter().all(|o| o.moved) && !own => {
                    return Found::Moved(Box::new(old.clone()));
                }
                still @ Answer::Still { .. } => {
                    return Found::Stands(UNPROVED, ended::what_runs(&still));
                }
            }
        }
        // Whatever a start left in it, or a person began there: herdr may not name it yet.
        match ended::capture(&self.cfg.mux, &v.pane).await {
            Ok(None) => {}
            Ok(Some(_)) => {
                return Found::Stands(
                    "a session still runs in the old coordinator's pane",
                    format!("a session still runs in its pane {}", v.pane),
                );
            }
            Err(_) if gone => {}
            Err(e) => return Found::Stands(MUTE, format!("what runs in {}: {e:#}", v.pane)),
        }
        // From before the old session's marks were kept: only its pane can tell of it.
        if gone && v.old.is_none() {
            return Found::Stands(
                UNPROVED,
                format!(
                    "its pane {} is closed, and whether the old session ended is not known",
                    v.pane
                ),
            );
        }
        match may_start_coordinator(&self.cfg.data_dir) {
            MayStart::Yes => {}
            // It is moved into a chat, or sits in one that is not up yet.
            MayStart::No => return Found::Wait,
            MayStart::Unreadable(why) => {
                return Found::Stands("the fleet cannot read where its coordinator sits", why);
            }
            MayStart::Unproved(why) => return Found::Stands(UNPROVED, why),
        }
        if own {
            return Found::Go;
        }
        if let Some(made) = &v.made
            && let Err(why) = self.vacancy_clear(session, made, v.since).await
        {
            return Found::Stands("it cannot be told whether the last try runs", why);
        }
        match v.next.is_some_and(|t| t > now) {
            true => Found::Wait,
            false => Found::Go,
        }
    }

    /// Closes the workspace a try made since `since`, once nothing runs in it. Why it stays, else.
    async fn vacancy_clear(
        &self,
        session: &str,
        made: &Made,
        since: DateTime<Utc>,
    ) -> Result<(), String> {
        let label = COORDINATOR;
        match self.pane_holds(&made.pane).await {
            // Its program may have outlived it. Only herdr's panes are told by a variable that
            // no later pane has.
            Holds::Gone if self.cfg.mux.is_herdr() => {
                let table = crate::kill::names().map_err(|e| format!("{e:#}"))?;
                let programs = table.keys().copied();
                let programs = programs.filter(|&pid| crate::kill::is_agent_program(&table, pid));
                let at = (made.pane.as_str(), self.cfg.session.as_str());
                // SAFETY: getuid has no precondition and cannot fail.
                let uid = unsafe { libc::getuid() };
                let theirs = |pid| crate::platform::owner(pid).is_some_and(|o| o != uid);
                let (environ, started) = (crate::platform::environ, crate::platform::started_exact);
                if let Some(why) = outlived(at, since, programs, theirs, environ, started) {
                    return Err(format!(
                        "the workspace \"{label}\" ({}) of the last try is closed, and {why}",
                        made.workspace
                    ));
                }
            }
            Holds::Gone => {}
            Holds::Agent(_) => {
                return Err(format!(
                    "a start that was not clear has a program in the workspace \"{label}\" \
                     ({}): look there",
                    made.workspace
                ));
            }
            Holds::Unknown(e) => {
                return Err(format!(
                    "what the workspace \"{label}\" ({}) holds cannot be read: {e}",
                    made.workspace
                ));
            }
            Holds::Shell => {
                let quiet = self.only_shell(&made.pane).await
                    && matches!(ended::capture(&self.cfg.mux, &made.pane).await, Ok(None));
                if !quiet {
                    return Err(format!(
                        "something still runs in the workspace \"{label}\" ({}) of the last try",
                        made.workspace
                    ));
                }
                self.close_made(made)
                    .await
                    .map_err(|e| format!("close the workspace {}: {e:#}", made.workspace))?;
            }
        }
        let Some(dir) = self.cfg.config_dir.as_deref() else {
            return Ok(());
        };
        let attempt = match rotate::read_rotation(dir).await {
            Ok(r) => r.last_attempt(),
            Err(e) => return Err(format!("{e:#}")),
        };
        let gone = Move::Made {
            attempt,
            session: session.into(),
            made: None,
        };
        match self.vacancy_move(dir, gone).await {
            Some(_) => Ok(()),
            None => Err("the end of the last try could not be written down".into()),
        }
    }

    /// On herdr the workspace. Elsewhere its one pane: in Orca a workspace is the whole folder,
    /// with a person's terminals, and closing it closes nothing.
    async fn close_made(&self, made: &Made) -> Result<()> {
        let mux = &self.cfg.mux;
        match mux.is_herdr() {
            true => {
                let asked = json!({ "workspace_id": made.workspace });
                herdr_call(mux, "workspace.close", asked).await?
            }
            false => herdr_call(mux, "pane.close", json!({ "pane_id": made.pane })).await?,
        };
        Ok(())
    }

    async fn vacancy_try(&self, dir: &Path, attempt: u32, session: &str, v: &Vacancy) {
        let begun = tokio::time::Instant::now();
        let start = self.vacancy_start(dir, attempt, session, v);
        #[cfg(test)]
        let (begun, start) = self.while_held(begun, start).await;
        let done = match tokio::time::timeout(TRY_LIMIT, start).await {
            Ok(Ok(up)) => {
                let left = TRY_LIMIT.saturating_sub(begun.elapsed());
                self.vacancy_recorded(session, v, &up.pane, left)
                    .await
                    .map(|()| up)
            }
            Ok(Err(e)) => Err(e),
            Err(_) => Err(anyhow::anyhow!("the start got no answer in time")),
        };
        let e = match done {
            Ok(up) => {
                let data = &self.cfg.data_dir;
                crate::starts::coordinator(data, &v.agent, &up.kind, &up.args, &up.folder);
                // Else the look at the dead try finds it up and ends the vacancy.
                if let Err(e) = rotate::finish_rotation(dir, attempt, session).await {
                    eprintln!("agent-fleet host: write down the new coordinator: {e:#}");
                }
                rotate::mark_handover_read(dir);
                eprintln!("agent-fleet host: a new coordinator runs in {}", up.pane);
                self.vacancy_tell(v, &up.pane).await;
                return;
            }
            Err(e) => e,
        };
        let reason = format!("{e:#}");
        eprintln!("agent-fleet host: the start of a new coordinator failed: {reason}");
        let fail = Move::Fail {
            attempt,
            session: session.into(),
            reason,
            at_shell: true,
            at: Utc::now(),
        };
        if let Some(Rotation::Vacant { vacancy, .. }) = self.vacancy_move(dir, fail).await
            && let Some(made) = &vacancy.made
        {
            let clear = self.vacancy_clear(session, made, vacancy.since);
            if let Ok(Err(why)) = tokio::time::timeout(LOOK_LIMIT, clear).await {
                eprintln!("agent-fleet host: {why}");
            }
        }
        self.vacancy_card(dir).await;
    }

    /// Waits until the record has a new session of the coordinator: a program that is seen may
    /// still end at once, not signed in or refusing an option. While the hub is away the time does not run:
    /// that alone is no failure. A program that is gone is one at any time.
    async fn vacancy_recorded(
        &self,
        session: &str,
        v: &Vacancy,
        pane: &str,
        mut left: Duration,
    ) -> Result<()> {
        let mut seen: Option<tokio::time::Instant> = None;
        loop {
            #[cfg(test)]
            if let Some(looks) = self.try_held.lock().unwrap().as_mut() {
                *looks += 1;
                left = TRY_LIMIT;
            }
            // First: the record may hold it for a while after its end.
            if self.program_gone(pane).await {
                bail!("the new session ended soon after its start");
            }
            let view = self.view()?;
            if roots(&view.state, Some((&v.agent, session))).is_empty() {
                seen = None;
            } else if self.stayed(*seen.get_or_insert_with(tokio::time::Instant::now)) {
                return Ok(());
            }
            if left.is_zero() {
                bail!("the new session did not come on the fleet's record in time");
            }
            tokio::time::sleep(RECORD_POLL).await;
            if self.following_hub() {
                left = left.saturating_sub(RECORD_POLL);
            }
        }
    }

    /// Runs `start` for as long as a test holds the time of a try. What is left of it, and since
    /// when its time runs.
    #[cfg(test)]
    async fn while_held<T>(
        &self,
        mut begun: tokio::time::Instant,
        start: impl Future<Output = T>,
    ) -> (tokio::time::Instant, impl Future<Output = T>) {
        let mut start = Box::pin(start);
        let mut done = None;
        while done.is_none() && self.try_held.lock().unwrap().is_some() {
            done = tokio::time::timeout(RECORD_POLL, &mut start).await.ok();
            begun = tokio::time::Instant::now();
        }
        let rest = async move {
            match done {
                Some(done) => done,
                None => start.await,
            }
        };
        (begun, rest)
    }

    /// Whether the new one, on the record since `seen`, has been there long enough.
    fn stayed(&self, seen: tokio::time::Instant) -> bool {
        #[cfg(test)]
        if let Some(looks) = self.stay_held.lock().unwrap().as_mut() {
            *looks += 1;
            return false;
        }
        seen.elapsed() >= STAYS
    }

    /// Whether nothing runs in `pane` but its shell. Not every multiplexer names what is in front
    /// (tmux): then no process may be under the shell. Cannot tell is no.
    async fn only_shell(&self, pane: &str) -> bool {
        let mux = &self.cfg.mux;
        if !matches!(self.pane_holds(pane).await, Holds::Shell) {
            return false;
        }
        match shell_alone(mux, pane).await {
            Some(alone) => alone,
            None => match ended::shell_of(mux, pane).await {
                Ok(Some(shell)) => {
                    let all = crate::platform::processes();
                    all.contains_key(&shell) && !all.values().any(|p| p.ppid == shell)
                }
                _ => false,
            },
        }
    }

    /// Whether the program started in `pane` has ended: three looks in a row.
    async fn program_gone(&self, pane: &str) -> bool {
        for look in 0..3 {
            if look > 0 {
                tokio::time::sleep(crate::pane_shell::LOOK_WAIT).await;
            }
            if !matches!(self.pane_holds(pane).await, Holds::Gone) && !self.only_shell(pane).await {
                return false;
            }
        }
        true
    }

    /// Whether a person started one a moment ago: the command notes it before it starts it. The
    /// host notes its own only once it is on the record.
    fn started_by_hand(&self, v: &Vacancy, now: DateTime<Utc>) -> bool {
        let by_command = format!("agent:{}/{}/{COORDINATOR}", self.cfg.host, self.cfg.session);
        [v.agent.as_str(), &by_command].iter().any(|id| {
            let crate::starts::Read::Found(r) = crate::starts::read(&self.cfg.data_dir, id) else {
                return false;
            };
            r.at.is_some_and(|at| at > v.since && now - at < BY_HAND)
        })
    }

    /// The start itself.
    async fn vacancy_start(
        &self,
        dir: &Path,
        attempt: u32,
        session: &str,
        v: &Vacancy,
    ) -> Result<Up> {
        let mux = &self.cfg.mux;
        // One written since is the newer word.
        let written = std::fs::read_to_string(rotate::handover_path(dir)).unwrap_or_default();
        let handover = match written.trim() {
            "" => &v.handover,
            _ => &written,
        };
        // The folder first: what its settings name is read into the command.
        let folder = match rotate::coordinator_folder(dir)? {
            Some(folder) => folder,
            None => self.vacancy_folder(v).await?,
        };
        let handover = aged(handover, v.since, Utc::now());
        let ready = rotate::prepare(dir, &v.agent, &v.pane, &handover, Some(&folder)).await?;
        let (pane, workspace) = self
            .fresh_workspace(&ready.name, &folder.to_string_lossy())
            .await
            .map_err(anyhow::Error::msg)?;
        // On disk before anything runs there: whoever looks next knows what to look at.
        let made = Move::Made {
            attempt,
            session: session.into(),
            made: Some(Made {
                pane: pane.clone(),
                workspace: workspace.clone(),
            }),
        };
        if let Err(e) = rotate::update_rotation(dir, &made).await {
            let made = Made { pane, workspace };
            if let Err(e) = self.close_made(&made).await {
                eprintln!(
                    "agent-fleet host: close the workspace {}: {e:#}",
                    made.workspace
                );
            }
            return Err(e);
        }
        crate::pane_setup::pane_ready(mux, &pane, &ready.name)
            .await
            .context("the shell of the new workspace did not answer")?;
        // The shell took a while: everything is asked again right before the start.
        match self.vacancy_found(v, session, true).await {
            Found::Go => {}
            Found::Stands(_, why) => bail!(why),
            _ => bail!("another coordinator came up, or the hub is away"),
        }
        rotate::record_old_gone(dir, attempt, session).await?;
        let starting = Move::Step {
            attempt,
            session: session.into(),
            step: Step::Starting { tries: 1 },
        };
        rotate::update_rotation(dir, &starting).await?;
        crate::typed::note_openings(&self.cfg.data_dir, &ready.argv);
        let skip = ready.argv.iter().position(|a| a == "--");
        let args = &ready.argv[skip.map_or(0, |i| i + 1)..];
        let params = json!({ "name": ready.name, "kind": ready.kind, "pane_id": pane,
            "args": args, "timeout_ms": START_MS });
        let mut said = herdr_call(mux, "agent.start", params.clone()).await;
        // The old pane at its shell may still have the name. No program has it then.
        if said.as_ref().is_err_and(|e| name_held_by(e, &v.pane))
            && matches!(self.pane_holds(&v.pane).await, Holds::Shell)
        {
            let free = json!({ "target": v.pane, "name": null });
            herdr_call(mux, "agent.rename", free)
                .await
                .context("take the name from the old pane")?;
            said = herdr_call(mux, "agent.start", params).await;
        }
        if let Err(e) = said
            // herdr can answer `timeout` while the program is still starting (#411).
            && !matches!(self.pane_holds(&pane).await, Holds::Agent(_))
        {
            return Err(e.context("herdr did not start it"));
        }
        if program_missing(mux, &pane).await {
            bail!(crate::pane_shell::not_started(mux, &pane).await);
        }
        rotate::named(mux, &pane, &ready.name).await?;
        Ok(Up {
            pane,
            args: args.to_vec(),
            kind: ready.kind,
            folder,
        })
    }

    /// Where the old one was started, else where its pane's shell stands: a person may have gone
    /// elsewhere in it since.
    async fn vacancy_folder(&self, v: &Vacancy) -> Result<PathBuf> {
        if let crate::starts::Read::Found(r) = crate::starts::read(&self.cfg.data_dir, &v.agent)
            && !r.folder.is_empty()
        {
            return Ok(r.folder.into());
        }
        if let Ok(Some(shell)) = ended::shell_of(&self.cfg.mux, &v.pane).await
            && let Some(at) = crate::platform::cwd(shell)
        {
            return Ok(at.into());
        }
        bail!("where the old coordinator stood is not known: set [coordinator] cwd")
    }

    async fn vacancy_tell(&self, v: &Vacancy, pane: &str) {
        let Ok(view) = self.view() else { return };
        for to in rotate::failure_recipients(&view.state, true) {
            let text = format!(
                "a new coordinator runs since {}, started by the host in the workspace \
                 \"{COORDINATOR}\" (pane {pane}); there was none since {}. What you sent in between \
                 is with it: do not send it again.",
                Utc::now().format("%H:%M UTC"),
                v.since.format("%-d %b %H:%M UTC")
            );
            if !self.tell_ref(to, "INFO", "coordinator-rotate", text).await {
                eprintln!("agent-fleet host: the new coordinator was not told of");
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::event::{Actor, ActorKind, Body, Envelope};
    use crate::host::tests::{FakeHerdr, FakePane, FakeStart, coordinator_role, fake_host_cfg};
    use crate::rotate::{read_rotation, rotation_path, update_rotation};

    const DEAD_PID: u32 = 999_999_999;
    pub const ROOT: &str = "agent:h/s/a";

    /// A host whose coordinator left its pane `w:1` in a rotation that then failed.
    pub(in crate::host::vacancy) struct Rig {
        pub host: Arc<Host>,
        pub fake: Arc<FakeHerdr>,
        pub cfg: PathBuf,
        pub session: String,
        /// The new program never comes on the record.
        unrecorded: std::sync::Mutex<bool>,
        dir: tempfile::TempDir,
    }

    fn by_host(body: Known) -> Envelope<Known> {
        let actor = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        Envelope::new(actor, "p", body)
    }

    fn old_session(dir: &Path) -> ended::Held {
        ended::Held {
            kind: "claude".into(),
            pid: DEAD_PID,
            started: Utc::now(),
            session: "old".into(),
            folder: dir.join("claude"),
            folder_set: Some(dir.join("claude").display().to_string()),
            program: dir.join("claude-program"),
            sees_shells: true,
            marks: [("AGENT_FLEET_AGENT".to_string(), "vacant-test".to_string())].into(),
        }
    }

    impl Rig {
        /// With the coordinator up and nothing rotating.
        pub async fn up() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let cfg = dir.path().join("cfg");
            std::fs::create_dir_all(&cfg).unwrap();
            std::fs::create_dir_all(dir.path().join("claude/sessions")).unwrap();
            let toml = format!(
                "[coordinator]\ncwd = {:?}\n",
                dir.path().display().to_string()
            );
            std::fs::write(cfg.join("fleet.toml"), toml).unwrap();
            let shown = ("> ", true);
            let (host, fake, _) =
                fake_host_cfg(dir.path(), "idle", "claude", shown, Some(cfg.clone())).await;
            fake.shell_pids
                .lock()
                .unwrap()
                .insert("w:1".into(), DEAD_PID.into());
            host.pretend_hub(true);
            let role = coordinator_role(ROOT).into_event();
            host.replica.lock().unwrap().append(&role).unwrap();
            let session = host.view().unwrap().state.session_of(ROOT).unwrap();
            Self {
                host,
                fake,
                cfg,
                session,
                unrecorded: Default::default(),
                dir,
            }
        }

        pub async fn rotating(&self, old: bool) {
            let me = std::process::id();
            let start = Move::Start {
                session: self.session.clone(),
                attempt: 1,
                agent: ROOT.into(),
                pid: me,
                pid_started: rotate::process_started(me),
                started: Utc::now(),
                handover: "do the thing".into(),
                pane: "w:1".into(),
            };
            update_rotation(&self.cfg, &start).await.unwrap();
            if old {
                let old = Move::Old {
                    attempt: 1,
                    session: self.session.clone(),
                    held: old_session(self.dir.path()),
                };
                update_rotation(&self.cfg, &old).await.unwrap();
            }
        }

        /// Its end is on the record too, unless `silent`.
        pub async fn vacant(silent: bool) -> Self {
            let rig = Self::up().await;
            rig.rotating(true).await;
            rotate::fail_rotation(&rig.cfg, 1, &rig.session, "it may still run".into(), true)
                .await
                .unwrap();
            *rig.fake.left.lock().unwrap() = true;
            if !silent {
                rig.down();
            }
            rig
        }

        pub fn add(&self, body: Known) -> String {
            let e = by_host(body).into_event();
            self.host.replica.lock().unwrap().append(&e).unwrap();
            e.id.clone()
        }

        pub fn down(&self) {
            self.down_of(&self.session);
        }

        fn down_of(&self, session: &str) {
            self.add(Known::AgentDown(crate::event::AgentDown {
                agent: ROOT.into(),
                reason: Some("agent left the pane".into()),
                session: Some(session.into()),
            }));
        }

        pub fn root_up(&self, agent: &str, host: &str, pane: &str) -> String {
            let up = json!({ "agent": agent, "host": host, "pane": pane, "kind": "claude",
                "state": "idle" });
            let id = self.add(Known::AgentUp(serde_json::from_value(up).unwrap()));
            let role = coordinator_role(agent).into_event();
            self.host.replica.lock().unwrap().append(&role).unwrap();
            id
        }

        /// One pass of the minute, and the end of the try it began.
        pub async fn pass(&self) {
            self.host.rotate_once(&mut false).await;
            self.tried().await;
        }

        /// Waits for the end of a try. A program that stays comes on the record.
        async fn tried(&self) {
            let mut noted = false;
            while self.host.vacancy_try.try_lock().is_err() {
                let started = *self.fake.start.lock().unwrap() != FakeStart::Fleeting;
                let rooms = self.fake.rooms.lock().unwrap().clone();
                if let Some((pane, _)) = rooms.iter().find(|(_, runs)| **runs && started)
                    && !noted
                    && !*self.unrecorded.lock().unwrap()
                {
                    self.root_up(ROOT, "h", pane);
                    noted = true;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }

        pub async fn now(&self) -> Rotation {
            read_rotation(&self.cfg).await.unwrap()
        }

        pub async fn vacancy(&self) -> Vacancy {
            match self.now().await {
                Rotation::Vacant { vacancy, .. } => *vacancy,
                other => panic!("not vacant: {other:?}"),
            }
        }

        /// The vacancy began then.
        fn since(&self, at: DateTime<Utc>) {
            let path = rotation_path(&self.cfg);
            let text = std::fs::read_to_string(&path).unwrap();
            let mut file: serde_json::Value = serde_json::from_str(&text).unwrap();
            file["vacant"]["vacancy"]["since"] = json!(at);
            std::fs::write(&path, file.to_string()).unwrap();
        }

        /// The next try is due now.
        pub fn hurry(&self) {
            let path = rotation_path(&self.cfg);
            let mut file: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            file["vacant"]["vacancy"]["next"] = serde_json::Value::Null;
            std::fs::write(&path, file.to_string()).unwrap();
        }

        pub fn starts(&self) -> usize {
            self.fake.starts.lock().unwrap().len()
        }

        pub fn rooms(&self) -> usize {
            self.fake.rooms.lock().unwrap().len()
        }

        pub fn old_pane_untouched(&self) {
            let typed = self.fake.typed.lock().unwrap();
            assert!(!typed.iter().any(|p| p == "w:1"), "{typed:?}");
        }
    }

    /// Condition A: whatever stands in the old pane's shell gets no key, and the new one is
    /// started in a workspace of its own, with the handover and the old one's name.
    #[tokio::test]
    async fn the_new_one_starts_in_a_workspace_of_its_own_and_the_old_pane_gets_no_key() {
        let rig = Rig::vacant(false).await;
        rig.pass().await;

        rig.old_pane_untouched();
        let now = rig.now().await;
        assert!(matches!(now, Rotation::Done { attempt: 2, .. }), "{now:?}");
        let start = rig.fake.starts.lock().unwrap()[0].clone();
        assert_eq!(
            (&start["pane_id"], &start["name"]),
            (&json!("n1:p1"), &json!("a"))
        );
        let args = start["args"].to_string();
        assert!(args.contains(rotate::PROMPT_FILE), "{args}");
        let prompt = std::fs::read_to_string(rig.cfg.join(rotate::PROMPT_FILE)).unwrap();
        assert!(prompt.contains("do the thing"), "the handover");
        assert!(
            prompt.contains("nobody was the coordinator for 0 h"),
            "its age"
        );
        let all = rig.host.replica.lock().unwrap().all().unwrap();
        let told = all.iter().any(|e| {
            matches!(&e.body, Body::Known(Known::MsgSent(m))
                if m.kind == "INFO" && m.text.contains("the workspace \"coordinator\""))
        });
        assert!(told, "the leads hear where it is, by what the screen shows");
        // A second look at the same minute starts no second one.
        rig.pass().await;
        assert_eq!(rig.starts(), 1);
    }

    /// The program is seen and gone again: not signed in, a refused option.
    #[tokio::test]
    async fn one_that_ends_before_it_is_on_the_record_does_not_end_the_vacancy() {
        let rig = Rig::vacant(false).await;
        *rig.fake.start.lock().unwrap() = FakeStart::Fleeting;
        rig.pass().await;
        let v = rig.vacancy().await;
        assert!(
            v.reason.contains("ended soon after its start"),
            "{}",
            v.reason
        );
        assert_eq!((v.tries, rig.starts(), rig.rooms()), (1, 1, 0));
        *rig.fake.start.lock().unwrap() = FakeStart::Works;
        rig.hurry();
        rig.pass().await;
        assert!(matches!(rig.now().await, Rotation::Done { attempt: 3, .. }));
    }

    /// A slow machine alone fails no start that works: this one takes the whole limit of a try.
    #[tokio::test]
    async fn a_start_as_slow_as_the_limit_of_a_try_still_works() {
        let rig = Rig::vacant(false).await;
        *rig.fake.start_takes.lock().unwrap() = TRY_LIMIT;
        rig.pass().await;
        let now = rig.now().await;
        assert!(matches!(now, Rotation::Done { attempt: 2, .. }), "{now:?}");
    }

    /// Seen and gone again, with the program on the record for a moment.
    #[tokio::test]
    async fn one_that_is_on_the_record_for_a_moment_does_not_end_the_vacancy() {
        let rig = Rig::vacant(false).await;
        *rig.unrecorded.lock().unwrap() = true;
        rig.host.rotate_once(&mut false).await;
        while rig.starts() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        *rig.host.stay_held.lock().unwrap() = Some(0);
        let up = rig.root_up(ROOT, "h", "n1:p1");
        // It goes once a look has seen it on the record, however long that took.
        while *rig.host.stay_held.lock().unwrap() == Some(0)
            && rig.host.vacancy_try.try_lock().is_err()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        rig.fake.rooms.lock().unwrap().insert("n1:p1".into(), false);
        rig.down_of(&up);
        rig.tried().await;
        assert_eq!((rig.vacancy().await.tries, rig.rooms()), (1, 0));
    }

    /// It runs and says nothing, at a question perhaps: no second one beside it.
    #[tokio::test]
    async fn one_that_never_comes_on_the_record_stays_and_gets_no_second_beside_it() {
        let rig = Rig::vacant(false).await;
        *rig.unrecorded.lock().unwrap() = true;
        // The hub away: no failure by that alone.
        rig.host.rotate_once(&mut false).await;
        // The start is over, and its time runs from here.
        while *rig.host.try_held.lock().unwrap() == Some(0) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        rig.host.pretend_hub(false);
        *rig.host.try_held.lock().unwrap() = None;
        tokio::time::sleep(TRY_LIMIT + Duration::from_secs(1)).await;
        assert!(matches!(rig.now().await, Rotation::Rotating { .. }));
        rig.host.pretend_hub(true);
        rig.tried().await;
        let v = rig.vacancy().await;
        assert!(v.reason.contains("in time") && v.made.is_some(), "{v:?}");
        rig.hurry();
        rig.pass().await;
        assert_eq!((rig.starts(), rig.rooms()), (1, 1));
        // It comes up after all.
        rig.root_up(ROOT, "h", "n1:p1");
        rig.pass().await;
        assert!(matches!(rig.now().await, Rotation::Idle { .. }));
    }

    /// The hub hears of a start by hand only in its first turn; its note is there before it.
    #[tokio::test]
    async fn a_start_by_hand_a_moment_ago_holds_the_hosts_own() {
        let rig = Rig::vacant(false).await;
        let id = "agent:h/s/coordinator";
        let folder = rig.dir.path();
        crate::starts::coordinator(rig.dir.path(), id, "claude", &[], folder);
        rig.pass().await;
        assert_eq!(rig.starts(), 0);
        assert!(rig.vacancy().await.reason.contains("another start"));
        let crate::starts::Read::Found(mut note) = crate::starts::read(rig.dir.path(), id) else {
            panic!("no note");
        };
        // The vacancy is older than the note in both.
        rig.since(Utc::now() - TimeDelta::minutes(10));
        note.at = Some(Utc::now() - TimeDelta::minutes(6));
        crate::starts::save(rig.dir.path(), &note);
        rig.pass().await;
        assert_eq!(rig.starts(), 1, "nobody came up");
    }

    #[tokio::test]
    async fn the_folder_is_where_it_was_started_not_where_its_shell_went() {
        let rig = Rig::vacant(false).await;
        std::fs::write(rig.cfg.join("fleet.toml"), "").unwrap();
        let own: u64 = std::process::id().into();
        rig.fake
            .shell_pids
            .lock()
            .unwrap()
            .insert("w:1".into(), own);
        let v = rig.vacancy().await;
        let shell = crate::platform::cwd(std::process::id()).map(PathBuf::from);
        let found = rig.host.vacancy_folder(&v).await;
        assert_eq!(found.ok(), shell, "no record: the shell's");
        crate::starts::coordinator(rig.dir.path(), ROOT, "claude", &[], rig.dir.path());
        let found = rig.host.vacancy_folder(&v).await.unwrap();
        assert_eq!(found, rig.dir.path());
    }

    /// #3253: the successor's command is built for the folder it starts in, so a `tui` named
    /// there is not overridden.
    #[tokio::test]
    async fn the_successor_takes_the_tui_of_the_folder_it_starts_in() {
        for named in [false, true] {
            let rig = Rig::up().await;
            let at = rig.dir.path().join("stood");
            std::fs::create_dir_all(at.join(".claude")).unwrap();
            if named {
                let file = at.join(".claude/settings.local.json");
                std::fs::write(file, r#"{"tui":"default"}"#).unwrap();
            }
            // No folder is configured: the start record says where the old one was started.
            std::fs::write(rig.cfg.join("fleet.toml"), "").unwrap();
            // The old one's own start, before there was a vacancy.
            crate::starts::coordinator(rig.dir.path(), ROOT, "claude", &[], &at);
            rig.rotating(true).await;
            rotate::fail_rotation(&rig.cfg, 1, &rig.session, "it may still run".into(), true)
                .await
                .unwrap();
            *rig.fake.left.lock().unwrap() = true;
            rig.down();
            rig.pass().await;
            assert_eq!(rig.starts(), 1);
            let file = rig.cfg.join("lean/fleet-settings.json");
            let text = std::fs::read_to_string(file).unwrap();
            let settings: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(settings["tui"].is_null(), named, "{settings}");
        }
    }

    /// The words of the tell: what was sent while there was none is the new one's to read.
    #[tokio::test]
    async fn what_was_sent_while_there_was_none_reaches_the_new_one() {
        let rig = Rig::vacant(false).await;
        for to in [ROOT, COORDINATOR] {
            let sent = json!({ "to": to, "kind": "QUESTION", "ref": "x", "text": "may I?" });
            rig.add(Known::MsgSent(serde_json::from_value(sent).unwrap()));
        }
        rig.pass().await;
        let view = rig.host.view().unwrap();
        let unread = view.state.unread_for(ROOT, Utc::now());
        let asked = unread.iter().filter(|(_, m)| m.text == "may I?");
        assert_eq!(asked.count(), 2);
    }

    /// Condition B: the end of the lost session may never have been written.
    #[tokio::test]
    async fn a_lost_session_that_is_still_up_on_the_record_does_not_stop_the_start() {
        let rig = Rig::vacant(true).await;
        rig.pass().await;
        assert_eq!(rig.starts(), 1);
        rig.old_pane_untouched();
    }

    /// Condition D: neither an open handover of a lead nor an unreadable number stops the look.
    #[tokio::test]
    async fn an_unreadable_rotate_at_tokens_does_not_stop_the_look() {
        let rig = Rig::vacant(false).await;
        let toml = format!(
            "[coordinator]\nrotate_at_tokens = \"many\"\ncwd = {:?}\n",
            rig.dir.path().display().to_string()
        );
        std::fs::write(rig.cfg.join("fleet.toml"), toml).unwrap();
        assert!(crate::fleet_config::coordinator_rotate_at_tokens(&rig.cfg).is_err());
        rig.pass().await;
        // The same file names the folder: the try says so.
        assert_eq!(rig.vacancy().await.tries, 1);
    }

    #[tokio::test]
    async fn an_open_handover_of_a_lead_does_not_stop_the_look() {
        let rig = Rig::vacant(false).await;
        let lead = "agent:h/s/lead";
        let asked = |agent: &str, replaces: Option<&String>| {
            let asked = json!({ "name": "lead", "agent": agent, "host": "h", "session": "s",
                "repo": "o/r", "branch": "b", "profile": "p", "brief": "b", "why": "w",
                "level": "domain-lead", "replaces": replaces });
            rig.add(Known::SpawnRequested(
                serde_json::from_value(asked).unwrap(),
            ))
        };
        let first = asked(lead, None);
        let up = json!({ "agent": lead, "host": "h", "pane": "w:5", "kind": "claude",
            "state": "idle" });
        rig.add(Known::AgentUp(serde_json::from_value(up).unwrap()));
        let role = json!({ "agent": lead, "level": "domain-lead" });
        rig.add(Known::AgentRole(serde_json::from_value(role).unwrap()));
        asked("agent:h/s/lead-2", Some(&first));
        let view = rig.host.view().unwrap();
        assert!(rotate::lead_handover_open(&view.state));
        rig.pass().await;
        assert_eq!(rig.starts(), 1);
    }

    /// Condition E: whether another computer has a coordinator is known only from the hub.
    #[tokio::test]
    async fn nothing_is_started_until_the_hub_answers() {
        let rig = Rig::vacant(false).await;
        rig.host.pretend_hub(false);
        rig.pass().await;
        assert_eq!(rig.starts(), 0);
        rig.host.pretend_hub(true);
        rig.pass().await;
        assert_eq!(rig.starts(), 1, "at the first pass after it");
    }

    #[tokio::test]
    async fn no_guard_no_start_and_the_next_try_once_it_is_back() {
        let rig = Rig::vacant(false).await;
        let away = crate::tmpdir::base().unwrap().join("no-guard");
        std::fs::create_dir_all(&away).unwrap();
        rig.pass().await;
        let v = rig.vacancy().await;
        assert!(v.reason.contains("claude is not started"), "{}", v.reason);
        assert_eq!((rig.starts(), rig.rooms(), v.made), (0, 0, None));
        rig.old_pane_untouched();
        std::fs::remove_dir(&away).unwrap();
        rig.hurry();
        rig.pass().await;
        assert_eq!(rig.starts(), 1);
    }

    #[tokio::test]
    async fn ten_failed_tries_leave_no_workspace() {
        let rig = Rig::vacant(false).await;
        *rig.fake.start.lock().unwrap() = FakeStart::Fails;
        // One close fails: the host keeps its note of the workspace for the next pass.
        *rig.fake.dropped.lock().unwrap() = Some("workspace.close");
        for n in 1..=10 {
            rig.pass().await;
            let v = rig.vacancy().await;
            assert_eq!(v.tries, n, "{v:?}");
            assert!(v.reason.contains("herdr did not start it"), "{}", v.reason);
            // Not before its pause: this pass starts nothing, and closes what a failed close left.
            rig.pass().await;
            assert_eq!(rig.starts(), n as usize);
            let v = rig.vacancy().await;
            assert_eq!((rig.rooms(), v.made.clone()), (0, None), "{v:?}");
            rig.hurry();
        }
        rig.old_pane_untouched();
    }

    #[tokio::test]
    async fn a_start_that_never_answers_ends_and_the_next_look_tries_again() {
        let rig = Rig::vacant(false).await;
        *rig.fake.start.lock().unwrap() = FakeStart::Silent;
        // The pass does not wait for it: the try cannot end yet.
        rig.host.rotate_once(&mut false).await;
        assert!(matches!(rig.now().await, Rotation::Rotating { .. }));
        while rig.starts() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        *rig.host.try_held.lock().unwrap() = None;
        rig.tried().await;
        assert!(rig.vacancy().await.reason.contains("no answer in time"));
        assert_eq!(rig.rooms(), 0, "nothing runs in it: closed");
        *rig.host.try_held.lock().unwrap() = Some(0);
        *rig.fake.start.lock().unwrap() = FakeStart::Works;
        rig.hurry();
        rig.pass().await;
        assert!(matches!(rig.now().await, Rotation::Done { attempt: 3, .. }));
    }

    impl Rig {
        /// As a try leaves it that could not prove its workspace `n9` empty.
        fn left_a_workspace(&self) {
            let path = rotation_path(&self.cfg);
            let mut file: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            file["vacant"]["vacancy"]["made"] = json!({ "pane": "n9:p1", "workspace": "n9" });
            std::fs::write(&path, file.to_string()).unwrap();
        }
    }

    /// #3264: the workspace is closed and the answer never comes: the next look sees that.
    #[tokio::test]
    async fn a_close_that_is_never_answered_does_not_end_the_tries() {
        let rig = Rig::vacant(false).await;
        *rig.fake.start.lock().unwrap() = FakeStart::Fails;
        *rig.fake.unanswered.lock().unwrap() = Some("workspace.close");
        rig.pass().await;
        assert_eq!((rig.vacancy().await.made.is_some(), rig.rooms()), (true, 0));
        *rig.fake.unanswered.lock().unwrap() = None;
        *rig.fake.start.lock().unwrap() = FakeStart::Works;
        rig.hurry();
        rig.pass().await;
        assert!(matches!(rig.now().await, Rotation::Done { attempt: 3, .. }));
        assert_eq!(rig.starts(), 2);
    }

    /// The card sends a person to it, and they close it. What was started in it may have outlived
    /// it: then no second one is started, until that is gone too.
    #[tokio::test]
    async fn a_closed_workspace_of_the_last_try_is_no_end_unless_its_program_runs_on() {
        let rig = Rig::vacant(false).await;
        rig.left_a_workspace();
        let session = rig.host.cfg.session.clone();
        let env = [
            ("HERDR_PANE_ID", "n9:p1"),
            ("HERDR_SESSION", session.as_str()),
        ];
        let at = rig.dir.path().join("claude-of-the-try");
        std::fs::create_dir(&at).unwrap();
        let program = crate::platform::running::Running::copy(&at.join("claude"), &env);
        rig.pass().await;
        let why = rig.vacancy().await.reason;
        assert!(why.contains("is closed, and process"), "{why}");
        assert_eq!(rig.starts(), 0);
        drop(program);
        rig.pass().await;
        assert!(matches!(rig.now().await, Rotation::Done { .. }));
        assert_eq!(rig.starts(), 1);
    }

    #[test]
    fn what_outlived_a_closed_pane_is_told_by_its_environment() {
        let now = Utc::now();
        let before = now - TimeDelta::hours(1);
        let env = |pane: &str, session: &str| {
            Some(format!("A=b\0HERDR_PANE_ID={pane}\0HERDR_SESSION={session}\0").into_bytes())
        };
        let ask = |env: Option<Vec<u8>>, started: Option<DateTime<Utc>>| {
            let since = now - TimeDelta::minutes(10);
            let of = |theirs: bool| {
                let env = |_| env.clone();
                outlived(("n9:p1", "s"), since, [7], |_| theirs, env, |_| started).is_some()
            };
            assert!(!of(true), "another user's");
            of(false)
        };
        assert!(ask(env("n9:p1", "s"), Some(now)));
        assert!(!ask(env("n9:p2", "s"), Some(now)), "another pane");
        assert!(!ask(env("n9:p1", "t"), Some(now)), "another server's");
        assert!(ask(None, Some(now)), "it may be the one");
        assert!(!ask(None, Some(before)), "older than the vacancy");
        assert!(!ask(None, None), "it is gone");
        for hidden in ["", "\0\0\0"] {
            let hidden = || Some(hidden.as_bytes().to_vec());
            assert!(ask(hidden(), Some(now)), "it may be the one");
            assert!(!ask(hidden(), Some(before)), "older than the vacancy");
        }
    }

    /// The old coordinator's pane is closed: its marks say whether it ended.
    #[tokio::test]
    async fn a_closed_pane_of_the_old_one_stops_the_start_only_without_proof_of_its_end() {
        let rig = Rig::vacant(false).await;
        rig.fake.shut.lock().unwrap().push("w:1".into());
        let path = rotation_path(&rig.cfg);
        let file: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let old_is = |old: serde_json::Value| {
            let mut file = file.clone();
            file["vacant"]["vacancy"]["old"] = old;
            std::fs::write(&path, file.to_string()).unwrap();
        };
        old_is(serde_json::Value::Null);
        rig.pass().await;
        let why = rig.vacancy().await.reason;
        assert!(why.contains("whether the old session ended is not known"));
        // It outlived its pane.
        let mut alive = old_session(rig.dir.path());
        alive.pid = std::process::id();
        alive.started = crate::platform::started_exact(alive.pid).unwrap();
        old_is(serde_json::to_value(&alive).unwrap());
        rig.pass().await;
        let why = rig.vacancy().await.reason;
        assert!(why.contains("the old session's process"), "{why}");
        assert_eq!(rig.starts(), 0);
        old_is(serde_json::to_value(old_session(rig.dir.path())).unwrap());
        rig.pass().await;
        assert!(matches!(rig.now().await, Rotation::Done { .. }));
        assert_eq!(rig.starts(), 1);
    }

    /// Only herdr's own word for a closed pane is one, and a moved pane is none.
    #[tokio::test]
    async fn what_herdr_says_of_a_pane_without_an_agent() {
        let rig = Rig::vacant(false).await;
        let says = async |pane_get: Option<FakePane>| {
            *rig.fake.pane_get.lock().unwrap() = pane_get;
            rig.host.pane_holds("n9:p1").await
        };
        assert!(matches!(says(None).await, Holds::Gone));
        let words = "x: pane_not_found";
        let other = says(Some(Err(words))).await;
        assert!(matches!(other, Holds::Unknown(_)), "text is not the code");
        let shell = says(Some(Ok(json!({ "pane": { "pane_id": "n9:p1" } })))).await;
        assert!(matches!(shell, Holds::Shell));
        let moved = json!({ "pane": { "pane_id": "n10:p1", "agent": "claude" } });
        assert!(matches!(says(Some(Ok(moved))).await, Holds::Agent(None)));
        assert!(matches!(says(Some(Ok(json!({})))).await, Holds::Unknown(_)));
    }

    /// Condition 2: herdr said no and a program came up all the same.
    #[tokio::test]
    async fn no_second_one_beside_a_start_that_is_not_clear() {
        let rig = Rig::vacant(false).await;
        *rig.fake.start.lock().unwrap() = FakeStart::Fails;
        rig.pass().await;
        rig.left_a_workspace();
        rig.fake.rooms.lock().unwrap().insert("n9:p1".into(), true);
        rig.hurry();
        rig.pass().await;
        assert_eq!(
            (rig.starts(), rig.rooms()),
            (1, 1),
            "neither started nor closed"
        );
        assert!(
            rig.vacancy()
                .await
                .reason
                .contains("the workspace \"coordinator\" (n9)")
        );
        rig.fake.rooms.lock().unwrap().insert("n9:p1".into(), false);
        *rig.fake.start.lock().unwrap() = FakeStart::Works;
        rig.pass().await;
        assert_eq!(
            (rig.starts(), rig.rooms()),
            (2, 1),
            "the old one closed, one new"
        );
    }

    /// Condition d: herdr keeps the name on the old pane for a while.
    #[tokio::test]
    async fn the_name_is_taken_from_the_old_pane_only_at_its_shell() {
        let rig = Rig::vacant(false).await;
        *rig.fake.start.lock().unwrap() = FakeStart::Named;
        rig.pass().await;
        assert_eq!(*rig.fake.freed.lock().unwrap(), ["w:1"]);
        assert!(matches!(rig.now().await, Rotation::Done { attempt: 2, .. }));
    }

    #[tokio::test]
    async fn another_program_in_the_old_pane_is_left_alone_and_nothing_is_started() {
        let rig = Rig::vacant(false).await;
        *rig.fake.left.lock().unwrap() = false;
        rig.fake
            .names
            .lock()
            .unwrap()
            .insert("w:1".into(), "mine".into());
        rig.pass().await;
        assert_eq!(rig.starts(), 0);
        assert!(rig.fake.freed.lock().unwrap().is_empty());
        assert!(
            rig.vacancy()
                .await
                .reason
                .contains("another program runs in its pane")
        );
        *rig.fake.blind.lock().unwrap() = true;
        rig.pass().await;
        assert_eq!(rig.starts(), 0, "cannot tell is no start");
    }

    /// Condition C: a person took the old conversation up again before its end was written.
    #[tokio::test]
    async fn the_old_session_back_in_its_pane_ends_the_vacancy() {
        let rig = Rig::vacant(true).await;
        *rig.fake.left.lock().unwrap() = false;
        rig.pass().await;
        let now = rig.now().await;
        assert!(
            matches!(
                now,
                Rotation::Failed {
                    at_shell: false,
                    ..
                }
            ),
            "{now:?}"
        );
        assert_eq!(rig.starts(), 0);
    }

    /// Condition 5: on another computer, or in a chat.
    #[tokio::test]
    async fn a_coordinator_up_anywhere_ends_the_vacancy() {
        let rig = Rig::vacant(false).await;
        rig.root_up("agent:other/s/coordinator", "other", "w:7");
        rig.pass().await;
        assert!(matches!(
            rig.now().await,
            Rotation::Idle { last_attempt: 1 }
        ));
        assert_eq!(rig.starts(), 0);
    }

    /// A try whose host stopped, or whose task panicked: its pid may even be this process.
    #[tokio::test]
    async fn a_try_nobody_runs_any_more_goes_back_to_vacant() {
        for pid in [std::process::id(), DEAD_PID] {
            let rig = Rig::vacant(false).await;
            let again = Move::Again {
                attempt: 2,
                session: rig.session.clone(),
                pid,
                pid_started: rotate::process_started(std::process::id()),
                started: Utc::now(),
            };
            update_rotation(&rig.cfg, &again).await.unwrap();
            *rig.fake.start.lock().unwrap() = FakeStart::Fails;
            rig.pass().await;
            let v = rig.vacancy().await;
            assert_eq!((v.tries, rig.starts()), (1, 0), "its pause first: {v:?}");
            rig.hurry();
            rig.pass().await;
            assert_eq!(rig.starts(), 1);
        }
    }

    /// Condition 4: a file of a program from before `Vacant`.
    #[tokio::test]
    async fn an_older_programs_failure_at_its_shell_is_taken_over() {
        for known in [true, false] {
            let rig = Rig::up().await;
            *rig.fake.left.lock().unwrap() = true;
            rig.down();
            let session = if known {
                rig.session.as_str()
            } else {
                "nobody"
            };
            let at = Utc::now() - TimeDelta::hours(2);
            let file = json!({ "state": "failed", "attempt": 4, "session": session,
                "reason": "gone", "at_shell": true, "at": at });
            std::fs::write(rotation_path(&rig.cfg), file.to_string()).unwrap();
            rig.pass().await;
            assert_eq!(rig.starts(), usize::from(known), "known: {known}");
        }
    }
}
