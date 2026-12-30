//! `agent-fleet coordinator move` (#2227): the person's command that puts the coordinator into a
//! T3 Code chat, or takes it back. Into the chat it only checks, takes the yes and writes the
//! first state of the move; the running host does the rest. `coordinator claim` is what the new
//! chat runs.

use std::io::{BufRead, IsTerminal, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::Utc;

use crate::right::Stage;
use crate::seat::{self, At, COORDINATOR, Place, Read, Seat};
use crate::seat_move::{self, Notes};
use crate::*;

/// How long the command watches; the host goes on without it.
const WATCH: Duration = Duration::from_secs(40 * 60);
/// How long the new chat waits to be seated: under the two minutes its own tool call has.
const CLAIM_WAIT: Duration = Duration::from_secs(90);
/// The longest `t3` may take to make or end a session.
const T3_LIMIT: Duration = Duration::from_secs(30);

/// Where the person's yes to the move came from.
#[derive(Clone, Copy, PartialEq)]
enum Yes {
    /// To be typed here, after the words.
    Ask,
    /// Said to `setup`, which wrote it down.
    Recorded,
}

/// Whether the chat's commands would reach another fleet: from the default instance, a command
/// goes to the instance named after its session (`client::session_instance`). One with no hub yet
/// counts here whoever's session it is, and so does a bare data folder: a hub may start in it.
fn another_fleet_takes(
    instance: &str,
    session: &str,
    base: &std::path::Path,
    config: Option<&std::path::Path>,
) -> bool {
    let of = |above: &std::path::Path| client::instance_dir(above, session);
    instance == client::DEFAULT_INSTANCE
        && session != instance
        && (of(base).is_dir() || config.is_some_and(|c| client::is_known(&of(base), Some(&of(c)))))
}

pub(crate) async fn into_chat(ctx: &Ctx) -> Result<()> {
    person_at_a_terminal()?;
    move_into_chat(ctx, Yes::Ask).await
}

/// For `setup`, on the person's yes in its own record: it may run for an agent, with no terminal.
/// Nothing else gets past [`person_at_a_terminal`].
pub(crate) async fn into_chat_for_setup(ctx: &Ctx) -> Result<()> {
    if !crate::cli::onboard::chat_agreed(&ctx.paths.dir)? {
        bail!("setup's record holds no yes to the chat");
    }
    move_into_chat(ctx, Yes::Recorded).await
}

/// What of an earlier coordinator may still run, where the one here is not moved (#2828). For
/// `setup`, before it writes down that it tried. `None` also where no coordinator is found: the
/// move itself says that.
pub(crate) async fn refused_for_setup(ctx: &Ctx) -> Option<String> {
    let state = ctx.client().ok()?.state().await.ok()?;
    let root = state.coordinator()?;
    let agent = state.agents.get(root)?;
    let (session, pane) = (root.split('/').nth(1)?, agent.pane.as_deref()?);
    if agent.host != ctx.host_name() {
        return None;
    }
    let mux = || super::peek::mux_of(ctx, session);
    refused_beside(&ctx.paths.dir, mux, pane).await
}

/// An earlier coordinator may still run, so the one that sits is not moved.
#[derive(Debug)]
pub(crate) struct EarlierRuns(
    /// What of it runs, with the command that ends it.
    pub(crate) String,
);

impl std::fmt::Display for EarlierRuns {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&seat_move::not_moved(&self.0))
    }
}

impl std::error::Error for EarlierRuns {}

/// What the list says of an earlier coordinator; the one in `pane` passes. The host asks the
/// same once more right before `/exit`.
async fn refused_beside(
    data: &Path,
    mux: impl FnOnce() -> Result<crate::mux::Mux>,
    pane: &str,
) -> Option<String> {
    use crate::ended::unproved;
    // Nothing stands there at all, as nearly always: no pane is asked.
    unproved::refusal(data)?;
    let ours = match mux() {
        Ok(mux) => crate::ended::capture(&mux, pane).await.ok().flatten(),
        Err(_) => None,
    };
    unproved::blocks_beside(data, ours.as_ref())
}

async fn move_into_chat(ctx: &Ctx, yes: Yes) -> Result<()> {
    let data = ctx.paths.dir.clone();
    let config = crate::fleet_config::machine_dir(&ctx.cli.instance).context("no config dir")?;
    let state = ctx.client()?.state().await?;
    if refused_here(&data, &state, &ctx.host_name()) {
        return Err(Refused.into());
    }
    let root = state
        .coordinator()
        .context("no coordinator is up")?
        .to_string();
    let agent = state.agents.get(&root).context("no coordinator is up")?;
    let host = ctx.host_name();
    if agent.host != host {
        bail!("the coordinator sits on {}: run this there", agent.host);
    }
    let session = root
        .split('/')
        .nth(1)
        .context("no session in its id")?
        .to_string();
    // The chat runs the same program; the way back types it into a pane, as `rotate` does.
    let kind = agent.kind.clone().unwrap_or_default();
    if !crate::program::start::rotates(Some(&kind)) {
        bail!("a {kind} coordinator cannot be moved into a chat");
    }
    let pane = agent.pane.clone().context("the coordinator has no pane")?;
    if !matches!(
        crate::fleet_config::mux_kind(&config)?,
        crate::fleet_config::MuxKind::Herdr
    ) {
        bail!("the move needs the agents in herdr");
    }
    crate::cli::onboard::services_at_rest(&data)?;
    match seat::read(&data) {
        Read::Missing | Read::Seat(Seat { at: At::Home, .. }) => {}
        Read::Seat(s) => bail!("the coordinator is moved or on its way: {:?}", s.at),
        Read::Unreadable(why) => bail!("{why}"),
    }
    if matches!(
        crate::rotate::read_rotation(&config).await?,
        crate::rotate::Rotation::Rotating { .. }
    ) {
        bail!("the coordinator is being rotated: try again when that is done");
    }
    if let Some(what) = refused_beside(&data, || super::peek::mux_of(ctx, &session), &pane).await {
        return Err(EarlierRuns(what).into());
    }
    let builds = same_build(ctx, &host).await?;
    let t3 = crate::mux::find_t3().context(
        "no `t3` program: open the T3 Code app once on this computer, it puts `t3` in ~/.local/bin",
    )?;
    let server = seat::server()?;
    let (base, above) = (client::Paths::base()?, crate::tmpdir::config_base());
    if another_fleet_takes(&ctx.cli.instance, &session, &base, above.as_deref()) {
        bail!(
            "another fleet on this computer is named {session}, as this fleet's session is: the \
             chat's commands would go to that one"
        );
    }
    let model = model(&config, &ctx.cli.instance, &kind)?;

    for line in &builds {
        println!("{line}");
    }
    if yes == Yes::Ask {
        ask(&model)?;
    }

    // The yes may have come an hour later.
    same_build(ctx, &host).await?;
    let token_file = data.join(seat::TOKEN);
    let place = Place {
        session,
        program: kind,
        url: server.url,
        token_file,
    };
    let before = seat_move::said(&data).len();
    // The token is made before the lock: the host waits on the lock with a blocked thread.
    with_token(&t3, T3_LIMIT, async |token| {
        let _held = seat::lock(&data)?;
        // One lock for both: a return after a crash begins only while no move does.
        if matches!(
            crate::rotate::read_rotation(&config).await?,
            crate::rotate::Rotation::Rotating { .. }
        ) {
            bail!("the coordinator is being rotated: try again when that is done");
        }
        if crash_return_under_way(&data, &root)? {
            bail!("the fleet is putting the coordinator right after a crash: try again after it");
        }
        if !matches!(
            seat::read(&data),
            Read::Missing | Read::Seat(Seat { at: At::Home, .. })
        ) {
            bail!("another move began meanwhile");
        }
        // The last move's end may not have run yet: its session is ended here.
        let left = std::fs::read_to_string(data.join(seat::SESSION)).ok();
        token.write(&data)?;
        let seat = Seat::begin(place);
        seat_move::note(
            &data,
            &Notes {
                attempt: seat.attempt.clone(),
                pane: Some(pane),
                model,
                server: Some((server.pid, server.started)),
                ..Notes::default()
            },
        )?;
        seat::write(&data, &seat)?;
        Ok(left.map(|id| id.trim().to_string()))
    })
    .await?;
    let (from, kind) = (seat_move::noted(&data).and_then(|n| n.pane), kind_of(&data));
    let done = watch(&data, before, To::Chat).await;
    match &done {
        Ok(()) => {
            println!(
                "Approve its next commands of `{}` in the chat too.",
                program()
            );
            println!("{}", listing(ctx, LISTED_WAIT).await);
        }
        // There is no coordinator to follow into a new pane.
        Err(e) if e.is::<NoCoordinator>() => {}
        // Nothing moved home: the move waits for the person.
        Err(e) if e.is::<Refused>() => {}
        // The command that called it back follows it.
        Err(e) if e.is::<CalledBack>() => {
            println!("{HOME_DONE}");
            return Ok(());
        }
        // It went home by itself: in a new pane.
        Err(_) => follow(ctx, &data, from, kind).await,
    }
    done
}

const HOME_DONE: &str = "Done: the coordinator is in herdr.";

/// The new chat refused its first request: the move neither goes on nor ends by itself.
#[derive(Debug)]
pub(crate) struct Refused;

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::state::AWAY_NEW_REFUSED)
    }
}

impl std::error::Error for Refused {}

/// A person called the coordinator back while the move to the chat was still waited for.
#[derive(Debug)]
struct CalledBack;

impl std::fmt::Display for CalledBack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(seat_move::CALLED_BACK)
    }
}

impl std::error::Error for CalledBack {}

/// Whether the move under way on this computer stands at a chat that stopped before it took its
/// place. The seat first: a report about it may be older than the way back.
pub(crate) fn refused_here(data: &Path, state: &crate::state::State, host: &str) -> bool {
    waits_for_claim(&seat::read(data)) && state.new_chat_refused_on(host)
}

/// Says what the move does, and takes the typed yes.
fn ask(model: &str) -> Result<()> {
    let exe = program();
    println!(
        "\nThe coordinator moves into a T3 Code chat (model {model}).\n\
         - The chat asks you before it runs a command or changes a file (T3 Code calls this \
         Supervised), and waits for your answer, also while you are away. Two ways to be \
         asked less, both yours: allow `agent-fleet` in your own Claude settings (\"permissions\": \
         {{\"allow\": [\"Bash(agent-fleet:*)\"]}} in ~/.claude/settings.json, which covers commands written `agent-fleet`, not with a \
         whole path; the fleet does not write it; it holds for every Claude of yours, and lets each start agents, which ask \
         nothing), or pick Full \
         access in the chat, where it runs any command without asking.\n\
         - For this launch the fleet may act in your T3 Code; it ends that right after.\n\
         - Right after the start, open the chat `coordinator` and approve the commands of \
         agent-fleet: it is taking its place. Each stands there with the program's whole path: \
         `{exe} coordinator claim ...`, then `role me` and `repo ls`. Its commands that only look, \
         such as `read`, then run unasked.\n\
         - The coordinator that runs now is ended first; its pane is closed.\n\
         - The chat begins anew: it does not know the talk you had with the old coordinator. \
         Tasks, questions and messages stay.\n\
         - While T3 Code is closed nobody hands out work, and nothing starts it after a restart.\n\
         - Back again: agent-fleet coordinator move --to herdr"
    );
    print!("Type `yes` to move: ");
    std::io::stdout().flush()?;
    let mut said = String::new();
    std::io::stdin().lock().read_line(&mut said)?;
    if said.trim() != "yes" {
        bail!("not moved");
    }
    Ok(())
}

pub(crate) async fn back(ctx: &Ctx) -> Result<()> {
    person_at_a_terminal()?;
    take_back(ctx).await
}

async fn take_back(ctx: &Ctx) -> Result<()> {
    let data = ctx.paths.dir.clone();
    let before = seat_move::said(&data).len();
    if let Read::Seat(Seat {
        at: At::Seated { place, thread },
        ..
    }) = seat::read(&data)
        && crate::mux::chat_at_work(&data, &place, &thread).await
    {
        bail!(
            "the chat {thread} is at work or waits for an answer, and would go on beside the new \
             coordinator: wait until it rests, or stop it in T3 Code"
        );
    }
    let mut on_its_way = false;
    {
        let _held = seat::lock(&data)?;
        let seat = match seat::read(&data) {
            Read::Missing => bail!("the coordinator sits in no chat"),
            Read::Seat(seat) => seat,
            Read::Unreadable(why) => bail!("{why}"),
        };
        let next = match seat.at.clone() {
            At::Home | At::Returning { .. } => None,
            At::Agreed(_) => {
                if seat_move::noted(&data).is_some_and(|n| n.attempt == seat.attempt && n.asked) {
                    println!(
                        "The coordinator was asked to /exit. If it still leaves, {}",
                        seat_move::LOOK_FIRST
                    );
                }
                Some(At::Home)
            }
            At::OldEnded(place) | At::Starting { place, .. } => Some(At::Returning {
                place,
                thread: None,
            }),
            At::Seated { place, thread } => {
                println!(
                    "Archive the chat {thread} in T3 Code: it still believes it is the \
                     coordinator and may go on acting as one."
                );
                Some(At::Returning {
                    place,
                    thread: Some(thread),
                })
            }
        };
        if let Some(next) = next {
            let goes = matches!(next, At::Returning { .. });
            if goes {
                on_its_way = true;
                println!("Taking the coordinator back to herdr, about 40 s.");
                if matches!(seat.at, At::Starting { .. }) {
                    println!("The chat that never took its place may be archived in T3 Code.");
                }
            }
            seat::write(&data, &seat.advance(&seat.attempt, next)?)?;
            // Once written: the command that waits for the move says Done by this line.
            if goes {
                seat_move::log(&data, seat_move::CALLED_BACK);
            }
        }
    }
    let (from, kind) = (seat_move::noted(&data).and_then(|n| n.pane), kind_of(&data));
    watch(&data, before, To::Home).await?;
    follow(ctx, &data, from, kind).await;
    if on_its_way {
        println!("{HOME_DONE}");
    }
    Ok(())
}

/// The program of the coordinator that is moving, as the seat names it.
fn kind_of(data: &Path) -> Option<String> {
    match seat::read(data) {
        Read::Seat(Seat {
            at:
                At::Agreed(place)
                | At::OldEnded(place)
                | At::Starting { place, .. }
                | At::Seated { place, .. }
                | At::Returning { place, .. },
            ..
        }) => Some(place.program),
        _ => None,
    }
}

/// `setup`'s record follows the coordinator to its new pane, once it is home.
async fn follow(ctx: &Ctx, data: &Path, from: Option<String>, kind: Option<String>) {
    let home = matches!(
        seat::read(data),
        Read::Missing | Read::Seat(Seat { at: At::Home, .. })
    );
    if let (true, Some(from), Some(kind)) = (home, from, kind)
        && let Err(e) = crate::cli::onboard::follow_moved(ctx, &from, &kind).await
    {
        eprintln!("`agent-fleet setup --remove` will not know this coordinator: {e:#}");
    }
}

/// What the new chat runs, first of all.
pub(crate) async fn claim(ctx: &Ctx, word: &str) -> Result<()> {
    not_as(ctx.cli.me.as_deref())?;
    let data = &ctx.paths.dir;
    seat::claim(data, word, seat::var).context("refused: stop here and do nothing")?;
    let began = tokio::time::Instant::now();
    while began.elapsed() < CLAIM_WAIT {
        tokio::time::sleep(Duration::from_secs(2)).await;
        match seat::read(data) {
            Read::Seat(Seat {
                at: At::Seated { .. },
                ..
            }) => {
                println!("the role is yours");
                return Ok(());
            }
            Read::Seat(Seat {
                at: At::Starting { .. },
                ..
            }) => {}
            _ => bail!("the move was taken back: stop here and do nothing"),
        }
    }
    if seat::withdraw(data, seat::var)? {
        println!("the role is yours");
        return Ok(());
    }
    bail!("the host did not seat this chat: stop here and do nothing")
}

/// The claim proves who the chat's shell is, so one that says who it is proves nothing.
fn not_as(me: Option<&str>) -> Result<()> {
    if me.is_some() {
        bail!("refused: claim without --as and AGENT_FLEET_AGENT");
    }
    Ok(())
}

/// Where a command asked the coordinator to go.
#[derive(Clone, Copy, PartialEq, Eq)]
enum To {
    Chat,
    Home,
}

/// The move ended and no coordinator runs, in herdr or in a chat: whoever called it must not
/// say that one stayed.
#[derive(Debug)]
pub(crate) struct NoCoordinator(
    /// The host's reason, which names what to do.
    pub(crate) String,
);

impl std::fmt::Display for NoCoordinator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the move ended and no coordinator is left: see above")
    }
}

impl std::error::Error for NoCoordinator {}

/// How the watch ends, once the seat says the move is over.
fn over(seat: &Read, to: To) -> Option<Result<()>> {
    let home = matches!(seat, Read::Missing | Read::Seat(Seat { at: At::Home, .. }));
    match seat {
        Read::Unreadable(why) => Some(Err(anyhow::anyhow!("{why}"))),
        _ if home && to == To::Home => Some(Ok(())),
        _ if home => Some(Err(anyhow::anyhow!(
            "the move ended with the coordinator at home: see above"
        ))),
        Read::Seat(Seat {
            at: At::Seated { .. },
            ..
        }) if to == To::Chat => Some(Ok(())),
        _ => None,
    }
}

const ASK_AGAIN: Duration = Duration::from_secs(60);
/// A host that looks at once lists a seated chat in a moment; one that does not, within 30 s.
const LISTED_WAIT: Duration = Duration::from_secs(40);

/// Waits until the coordinator is listed in its chat, and says which it is: the move is done
/// for a person only then (#2707).
async fn listing(ctx: &Ctx, limit: Duration) -> &'static str {
    let began = tokio::time::Instant::now();
    loop {
        if let Ok((state, _)) = ctx.snapshot_state().await
            && state.coordinator_in(crate::mux::SEAT_PANE)
        {
            return "Done: the coordinator is in its chat, and the fleet lists it.";
        }
        if began.elapsed() >= limit {
            return "The coordinator sits in the chat; the fleet lists it within a minute: agent-fleet ps";
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}
/// The fleet's program as the chat is told to run it.
fn program() -> String {
    crate::cmdline::this_exe().map_or_else(
        |_| "agent-fleet".into(),
        |exe| crate::cmdline::sh_quote(&exe.to_string_lossy()).to_string(),
    )
}

/// What the person is to do, naming the commands as the chat shows them: with the whole path.
fn approve(program: &str) -> String {
    format!(
        "Open the chat `coordinator` in T3 Code and approve the commands that run `{program}`: \
         it is taking its place."
    )
}

fn waits_for_claim(seat: &Read) -> bool {
    matches!(
        seat,
        Read::Seat(Seat {
            at: At::Starting { .. },
            ..
        })
    )
}

/// Why the move that began at `from` in the host's log left no coordinator, where it did.
fn left_none(said: &str, from: usize) -> Option<String> {
    let new = said.get(from..).unwrap_or_default();
    let (_, after) = new.split_once(seat_move::NO_COORDINATOR)?;
    let line = after.lines().next().unwrap_or_default();
    Some(line.trim_start_matches(':').trim().to_string())
}

/// `text` without the lines that say `line`.
fn without(text: &str, line: &str) -> String {
    text.split_inclusive('\n')
        .filter(|l| !l.contains(line))
        .collect()
}

/// Prints what the host says until the move ends.
async fn watch(data: &Path, mut printed: usize, to: To) -> Result<()> {
    let began_at = printed;
    let began = tokio::time::Instant::now();
    let mut asked: Option<tokio::time::Instant> = None;
    loop {
        let said = seat_move::said(data);
        if let Some(new) = said.get(printed..).filter(|s| !s.is_empty()) {
            if to == To::Chat && new.contains(crate::state::AWAY_NEW_REFUSED) {
                // The line is the error's own words: not twice.
                print!("{}", without(new, crate::state::AWAY_NEW_REFUSED));
                return Err(Refused.into());
            }
            print!("{}", without(new, seat_move::CALLED_BACK));
            printed = said.len();
            if new.contains(seat_move::GAVE_UP) {
                bail!("the host gave up: see above");
            }
        }
        let seat = seat::read(data);
        if let Some(end) = over(&seat, to) {
            // The line that says why may have come after the look above.
            let rest = seat_move::said(data);
            let rest = rest.get(printed..).unwrap_or_default();
            print!("{}", without(rest, seat_move::CALLED_BACK));
            if to == To::Chat
                && let Some(why) = left_none(&seat_move::said(data), began_at)
            {
                return Err(NoCoordinator(why).into());
            }
            let since = seat_move::said(data);
            let since = since.get(began_at..).unwrap_or_default();
            if to == To::Chat && end.is_err() && since.contains(seat_move::CALLED_BACK) {
                return Err(CalledBack.into());
            }
            return end;
        }
        if to == To::Chat
            && waits_for_claim(&seat)
            && asked.is_none_or(|at| at.elapsed() >= ASK_AGAIN)
        {
            asked = Some(tokio::time::Instant::now());
            println!("{}", approve(&program()));
        }
        if began.elapsed() > WATCH {
            bail!(
                "still under way ({seat:?}): the host goes on by itself; see `agent-fleet doctor`"
            );
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// The move is a person's: it lets the fleet act in their T3 Code once, and T3 Code asks nobody.
pub(crate) fn person_at_a_terminal() -> Result<()> {
    let agent = ["CLAUDECODE", "AGENT_FLEET_AGENT"]
        .iter()
        .any(|k| std::env::var_os(k).is_some());
    if agent || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!("this is a person's command: type it in a terminal yourself");
    }
    Ok(())
}

/// The hub and every live host run this build, or the refusal that names who differs. The lines
/// answered name the hosts that are away. Only the way into the chat asks.
async fn same_build(ctx: &Ctx, host: &str) -> Result<Vec<String>> {
    let mine = cmdline::build();
    let update = "wait until the update is through, or run `agent-fleet self-update`";
    match ctx.client()?.hub_build().await? {
        Some(hub) if hub == mine => {}
        hub => bail!(
            "the hub runs {}, this command {mine}: {update}",
            hub.as_deref().unwrap_or("an older build")
        ),
    }
    // The host this moves on says it itself: a binary with no commit reports none to the hub.
    let here = crate::cmdline::running_build(&ctx.paths.dir);
    if here.as_deref() != Some(mine) {
        bail!(
            "the running host is {}, this command {mine}: {update}",
            here.as_deref().unwrap_or("an older build")
        );
    }
    let state = ctx.client()?.state().await?;
    // The note outlives the host that wrote it, and an older one started later writes none.
    if let Some(commit) = state.hosts.get(host).and_then(|h| h.commit.as_deref())
        && commit != mine
    {
        bail!("the running host is {commit}, this command {mine}: {update}");
    }
    let mut away = Vec::new();
    let live = |h: &crate::state::Host| crate::doctor::host_live(h.ts, Utc::now());
    if !state.hosts.get(host).is_some_and(live) {
        bail!("the host here, {host}, does not report: start it first");
    }
    for (name, h) in state.hosts.iter().filter(|(name, _)| *name != host) {
        if !live(h) {
            away.push(format!(
                "host {name} is away: update it before it comes back"
            ));
        } else if h.commit.as_deref() != Some(mine) {
            bail!(
                "host {name} runs {}, this command {mine}: {update}",
                h.commit.as_deref().unwrap_or("a build it does not name")
            );
        }
    }
    Ok(away)
}

/// The model of the coordinator, from the machine's own settings.
fn model(config: &Path, instance: &str, kind: &str) -> Result<String> {
    let wanted = crate::fleet_config::coordinator_model(config)?;
    if let Some(model) = wanted {
        return Ok(model);
    }
    let checkout = (crate::fleet_config::registered(config)?
        .into_values()
        .next())
    .context("no repository is connected")?;
    let (fleet, _) = crate::fleet_config::load(&checkout, instance)?;
    crate::cli::onboard::strongest_model(&fleet, kind)
        .context("name the chat's model: `model` under `[coordinator]` in fleet.toml")
}

/// A session of T3 Code for the host to read the chat with, for reading only.
struct Token {
    session: String,
    token: String,
}

impl Token {
    fn write(&self, data: &Path) -> Result<()> {
        for (name, value) in [(seat::SESSION, &self.session), (seat::TOKEN, &self.token)] {
            let file = data.join(name);
            std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(&file)
                .and_then(|mut f| f.write_all(value.as_bytes()))
                .with_context(|| format!("write {}", file.display()))?;
        }
        Ok(())
    }
}

/// Makes a token and gives it to `begin`, which returns the id of a session it replaced. A
/// session no move keeps is ended.
async fn with_token(
    t3: &Path,
    limit: Duration,
    begin: impl AsyncFnOnce(&Token) -> Result<Option<String>>,
) -> Result<()> {
    let token = mint(t3, limit).await?;
    match begin(&token).await {
        Ok(left) => {
            if let Some(left) = left.filter(|id| !id.is_empty() && *id != token.session) {
                end_session(t3, &left, limit).await;
            }
            Ok(())
        }
        Err(e) => {
            end_session(t3, &token.session, limit).await;
            Err(e)
        }
    }
}

async fn end_session(t3: &Path, id: &str, limit: Duration) {
    if let Err(e) = seat::revoke(t3, id, limit).await {
        eprintln!("A T3 Code session was not ended ({e:#}): `t3 auth session revoke {id}`");
    }
}

async fn mint(t3: &Path, limit: Duration) -> Result<Token> {
    let (session, token) = seat::issue(t3, limit, &["orchestration:read"], None).await?;
    Ok(Token { session, token })
}

/// Whether #2215 is putting this coordinator right just now. A file that is there and cannot
/// be read refuses: it may say so.
fn crash_return_under_way(data: &Path, root: &str) -> Result<bool> {
    let file = data.join("right.json");
    let text = match std::fs::read(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).with_context(|| format!("read {}", file.display())),
    };
    let stages: std::collections::BTreeMap<String, Stage> =
        serde_json::from_slice(&text).with_context(|| format!("read {}", file.display()))?;
    Ok(root.ends_with(COORDINATOR)
        && matches!(
            stages.get(root),
            Some(Stage::Due { .. } | Stage::Running { .. })
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only this computer's own move is stopped by a report: not one that went home since,
    /// nor another host's.
    #[test]
    fn an_old_report_of_a_refusal_stops_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let now = chrono::Utc::now();
        let mut state = crate::state::State::default();
        let host = |ts: chrono::DateTime<chrono::Utc>| {
            serde_json::from_value::<crate::state::Host>(serde_json::json!({
                "disk_free": 1, "disk_total": 2, "agents": 0, "ts": ts,
                "away": crate::state::AWAY_NEW_REFUSED }))
            .unwrap()
        };
        state.hosts.insert("here".into(), host(now));
        assert!(!refused_here(dir.path(), &state, "here"), "it went home");
        std::fs::write(
            crate::seat::path(dir.path()),
            r#"{"version":1,"attempt":"a","state":"starting","session":"s","program":"claude",
                "url":"http://127.0.0.1:1","token_file":"/none","word":"w"}"#,
        )
        .unwrap();
        assert!(refused_here(dir.path(), &state, "here"));
        assert!(!refused_here(dir.path(), &state, "elsewhere"), "its report");
        assert!(state.new_chat_refused(now));
        let later = now + chrono::Duration::minutes(4);
        assert!(!state.new_chat_refused(later), "a host not heard of");
    }

    /// #2828: said before the yes is asked for, in the words of every other start.
    #[tokio::test]
    async fn an_earlier_coordinator_that_may_still_run_refuses_the_command() {
        use crate::ended::unproved;
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let nobody = || panic!("nothing is noted: no pane is asked");
        assert_eq!(super::refused_beside(data, nobody, "w:1").await, None);
        // A program that keeps no records cannot be asked: its end stays not known.
        let held = crate::ended::Held {
            kind: "nothing".into(),
            pid: 1,
            started: chrono::Utc::now(),
            session: "s".into(),
            folder: data.into(),
            folder_set: None,
            program: data.join("x"),
            sees_shells: true,
            marks: Default::default(),
        };
        unproved::add(data, &held).unwrap();
        let noted = std::fs::read(unproved::path(data)).unwrap();
        let mux = || Ok(crate::mux::Mux::herdr(data.join("none.sock")));
        let what = super::refused_beside(data, mux, "w:1").await.unwrap();
        assert!(unproved::refusal(data).unwrap().contains(&what), "{what}");
        let said = super::EarlierRuns(what.clone()).to_string();
        println!("{said}");
        assert_eq!(
            said,
            format!(
                "the coordinator is not moved: {what}. The coordinator that sits now stays at \
                 work: start no other. Once the earlier one has ended, try the move again. If you \
                 are sure that it has ended and this still says it may run, take its record off \
                 yourself, in your own terminal: agent-fleet coordinator forget"
            )
        );
        assert_eq!(std::fs::read(unproved::path(data)).unwrap(), noted);
        assert_eq!(crate::seat::read(data), super::Read::Missing);
    }

    /// #2828: what the wait for a first turn names works then: the chat is called back, a late
    /// claim of it is refused, and the command that waited ends well.
    #[tokio::test(start_paused = true)]
    async fn a_chat_that_has_not_begun_can_be_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        std::fs::write(
            crate::seat::path(data),
            r#"{"version":1,"attempt":"a","state":"starting","session":"s","program":"claude",
                "url":"http://127.0.0.1:1","token_file":"/none","word":"w"}"#,
        )
        .unwrap();
        crate::seat::launched(data, "a", "mcp:chat").unwrap();
        crate::seat_move::say(data, crate::seat_move::NOT_BEGUN);
        let ctx = Ctx {
            cli: crate::cli::Cli::try_parse_from(["agent-fleet", "ps"]).unwrap(),
            paths: client::Paths { dir: data.into() },
        };
        let host = async {
            let back = || matches!(seat::read(data), Read::Seat(s) if matches!(s.at, At::Returning { .. }));
            while !back() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let chat = |k: &str| (k == "T3CODE_THREAD_ID").then(|| "mcp:chat".to_string());
            assert!(seat::claim(data, "w", chat).is_err(), "it begins too late");
            // The coordinator is home.
            crate::seat::remove(data).unwrap();
        };
        let waits = super::watch(data, 0, super::To::Chat);
        let (waited, back, ()) = tokio::join!(waits, super::take_back(&ctx), host);
        back.unwrap();
        assert!(waited.unwrap_err().is::<super::CalledBack>());
    }

    /// #2828: a first turn that begins late is waited for, and the command ends well.
    #[tokio::test(start_paused = true)]
    async fn a_chat_that_begins_late_is_waited_for_until_it_is_seated() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let seat = |state: &str, of: &str| {
            let text = format!(
                r#"{{"version":1,"attempt":"a","state":"{state}","session":"s",
                "program":"claude","url":"http://127.0.0.1:1","token_file":"/none",{of}}}"#
            );
            std::fs::write(crate::seat::path(data), text).unwrap();
        };
        seat("starting", r#""word":"w""#);
        crate::seat_move::say(data, crate::seat_move::NOT_BEGUN);
        let began = tokio::time::Instant::now();
        let seated = async {
            tokio::time::sleep(Duration::from_secs(20 * 60)).await;
            seat("seated", r#""thread":"t""#);
        };
        let (end, ()) = tokio::join!(super::watch(data, 0, super::To::Chat), seated);
        end.unwrap();
        assert!(began.elapsed() >= Duration::from_secs(20 * 60));
        // One that really stopped ends the wait at once.
        seat("starting", r#""word":"w""#);
        crate::seat_move::say(data, crate::state::AWAY_NEW_REFUSED);
        let began = tokio::time::Instant::now();
        let end = super::watch(data, 0, super::To::Chat).await.unwrap_err();
        assert!(end.is::<super::Refused>(), "{end:#}");
        assert!(began.elapsed() < Duration::from_secs(2));
    }

    /// The words a refused first request and a call back end the waiting command with.
    #[tokio::test]
    async fn a_refused_request_and_a_call_back_end_the_wait_for_the_chat() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        std::fs::write(
            crate::seat::path(data),
            r#"{"version":1,"attempt":"a","state":"starting","session":"s","program":"claude",
                "url":"http://127.0.0.1:1","token_file":"/none","word":"w"}"#,
        )
        .unwrap();
        crate::seat_move::say(data, crate::state::AWAY_NEW_REFUSED);
        let end = super::watch(data, 0, super::To::Chat).await.unwrap_err();
        assert!(end.is::<super::Refused>(), "{end:#}");
        assert_eq!(end.to_string(), crate::state::AWAY_NEW_REFUSED);
        // The way back reads past that line: it began after it.
        let began = crate::seat_move::said(data).len();
        crate::seat_move::say(data, crate::seat_move::CALLED_BACK);
        std::fs::remove_file(crate::seat::path(data)).unwrap();
        let end = super::watch(data, began, super::To::Chat)
            .await
            .unwrap_err();
        assert!(end.is::<super::CalledBack>(), "{end:#}");
        super::watch(data, began, super::To::Home).await.unwrap();
    }

    /// #2227: the ordinary install, instance and session both `default`, moves.
    #[test]
    fn only_another_fleet_named_as_the_session_stops_a_move() {
        let dir = tempfile::tempdir().unwrap();
        let (base, config) = (dir.path().join("data"), dir.path().join("config"));
        let takes = |instance: &str, session: &str| {
            another_fleet_takes(instance, session, &base, Some(&config))
        };
        std::fs::create_dir_all(base.join("instances/work")).unwrap();
        assert!(!takes("default", "default"));
        assert!(takes("default", "work"));
        assert!(!takes("work", "work"));
        // Set up and with no data folder yet (#3016).
        assert!(!takes("default", "new"));
        std::fs::create_dir_all(config.join("instances/new")).unwrap();
        std::fs::write(config.join("instances/new/fleet.toml"), "").unwrap();
        assert!(takes("default", "new"));
    }

    #[test]
    fn a_claim_that_says_who_it_is_does_not_count() {
        assert!(not_as(Some("agent:box/s/coordinator")).is_err());
        assert!(not_as(None).is_ok());
    }

    /// A `t3` of the test's own, by its path: `issue` does `issue`, a revoke is noted.
    fn t3(dir: &Path, issue: &str) -> std::path::PathBuf {
        let file = dir.join("t3");
        let revoked = dir.join("revoked");
        let script = format!(
            "#!/bin/sh\nif [ \"$3\" = revoke ]; then echo \"$4\" >> '{}'; exit 0; fi\n{issue}\n",
            revoked.display()
        );
        crate::write_script(&file, &script);
        file
    }

    fn revoked(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("revoked")).unwrap_or_default()
    }

    #[tokio::test]
    async fn a_t3_that_hangs_holds_no_lock_and_ends_the_command() {
        let dir = tempfile::tempdir().unwrap();
        let hangs = t3(dir.path(), "exec /bin/sleep 30");
        let run = with_token(&hangs, Duration::from_millis(500), async |_| {
            panic!("no token, no move")
        });
        let meanwhile = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            drop(seat::lock(dir.path()).unwrap());
        };
        let (ran, ()) = tokio::join!(run, meanwhile);
        let why = format!("{:#}", ran.unwrap_err());
        assert!(why.contains("did not end"), "{why}");
    }

    #[tokio::test]
    async fn a_session_no_move_keeps_is_ended() {
        let dir = tempfile::tempdir().unwrap();
        let ok = t3(dir.path(), r#"echo '{"sessionId":"new","token":"secret"}'"#);
        let limit = Duration::from_secs(30);
        let refused = with_token(&ok, limit, async |_| bail!("another move began meanwhile"));
        assert!(refused.await.is_err());
        assert_eq!(revoked(dir.path()), "new\n");
        with_token(&ok, limit, async |_| Ok(Some("old".into())))
            .await
            .unwrap();
        assert_eq!(revoked(dir.path()), "new\nold\n");
    }

    #[test]
    fn a_watch_ends_well_only_where_it_was_asked_to_go() {
        assert!(over(&Read::Missing, To::Home).unwrap().is_ok());
        assert!(over(&Read::Missing, To::Chat).unwrap().is_err());
        // Only this move's lines count.
        let log = format!("earlier: {}\n", seat_move::NO_COORDINATOR);
        assert_eq!(left_none(&log, log.len()), None);
        let now = format!("{log}given up and {}\n", seat_move::NO_COORDINATOR);
        assert_eq!(left_none(&now, log.len()).as_deref(), Some(""));
        let why = format!(
            "{log}given up and {}: look first\nmore\n",
            seat_move::NO_COORDINATOR
        );
        assert_eq!(left_none(&why, log.len()).as_deref(), Some("look first"));
    }

    #[test]
    fn a_right_file_that_cannot_be_read_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let root = "agent:box/s/coordinator";
        assert!(!crash_return_under_way(dir.path(), root).unwrap());
        std::fs::write(dir.path().join("right.json"), "{").unwrap();
        assert!(crash_return_under_way(dir.path(), root).is_err());
    }
}
