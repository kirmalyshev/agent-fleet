//! `agent-fleet coordinator move` (#2227): the person's command that puts the coordinator into a
//! T3 Code chat, or takes it back. Into the chat it only checks, takes the yes and writes the
//! first state of the move; the running host does the rest. `coordinator claim` is what the new
//! chat runs.

use std::io::{BufRead, IsTerminal, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::Utc;

use crate::right::Stage;
use crate::seat::{self, At, COORDINATOR, PANE_MARKS, Place, Read, Seat};
use crate::seat_move::{self, Notes};
use crate::*;

/// How long the command watches; the host goes on without it.
const WATCH: Duration = Duration::from_secs(20 * 60);
const TOKEN: &str = "coordinator-t3.token";

pub(crate) async fn into_chat(ctx: &Ctx) -> Result<()> {
    person_at_a_terminal()?;
    let data = ctx.paths.dir.clone();
    let config = crate::fleet_config::machine_dir(&ctx.cli.instance).context("no config dir")?;
    let state = ctx.client()?.state().await?;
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
    let builds = same_build(ctx, &host).await?;
    let t3 = crate::mux::find_t3().context(
        "no `t3` program: open the T3 Code app once on this computer, it puts `t3` in ~/.local/bin",
    )?;
    let url = server_url()?;
    if ctx.cli.instance == client::DEFAULT_INSTANCE
        && client::Paths::instances()?
            .iter()
            .any(|(name, _)| *name == session)
    {
        bail!(
            "another fleet on this computer is named {session}, as this fleet's session is: the \
             chat's commands would go to that one"
        );
    }
    let model = model(&config, &ctx.cli.instance, &kind)?;

    for line in &builds {
        println!("{line}");
    }
    println!(
        "\nThe coordinator moves into a T3 Code chat (model {model}).\n\
         - The chat runs with FULL ACCESS: it runs commands on this computer without asking.\n\
         - The coordinator that runs now is ended first; its pane is closed.\n\
         - While T3 Code is closed nobody hands out work, and nothing starts it after a restart.\n\
         - Back again: agent-fleet coordinator move --to herdr"
    );
    print!("Type `yes` to give the chat full access and move: ");
    std::io::stdout().flush()?;
    let mut said = String::new();
    std::io::stdin().lock().read_line(&mut said)?;
    if said.trim() != "yes" {
        bail!("not moved");
    }

    // The yes may have come an hour later.
    same_build(ctx, &host).await?;
    let token_file = data.join(TOKEN);
    mint(&t3, &token_file).await?;
    let place = Place {
        session,
        program: kind,
        url,
        token_file,
    };
    let before = seat_move::said(&data).len();
    {
        let _held = seat::lock(&data)?;
        // One lock for both: a return after a crash begins only while no move does.
        if crash_return_under_way(&data, &root) {
            bail!("the fleet is putting the coordinator right after a crash: try again after it");
        }
        if !matches!(
            seat::read(&data),
            Read::Missing | Read::Seat(Seat { at: At::Home, .. })
        ) {
            bail!("another move began meanwhile");
        }
        let seat = Seat::begin(place);
        seat_move::note(
            &data,
            &Notes {
                attempt: seat.attempt.clone(),
                pane: Some(pane),
                model,
            },
        )?;
        seat::write(&data, &seat)?;
    }
    watch(&data, before).await
}

pub(crate) async fn back(ctx: &Ctx) -> Result<()> {
    person_at_a_terminal()?;
    let data = ctx.paths.dir.clone();
    let before = seat_move::said(&data).len();
    {
        let _held = seat::lock(&data)?;
        let seat = match seat::read(&data) {
            Read::Missing => bail!("the coordinator sits in no chat"),
            Read::Seat(seat) => seat,
            Read::Unreadable(why) => bail!("{why}"),
        };
        let next = match seat.at.clone() {
            At::Home | At::Returning { .. } => None,
            At::Agreed(_) => Some(At::Home),
            At::OldEnded(place) | At::Starting { place, .. } => Some(At::Returning {
                place,
                thread: None,
            }),
            At::Seated { place, thread } => {
                println!("Archive the chat {thread} in T3 Code: it is the coordinator no more.");
                Some(At::Returning {
                    place,
                    thread: Some(thread),
                })
            }
        };
        if let Some(next) = next {
            seat::write(&data, &seat.advance(&seat.attempt, next)?)?;
        }
    }
    watch(&data, before).await
}

/// What the new chat runs, first of all.
pub(crate) async fn claim(ctx: &Ctx, word: &str) -> Result<()> {
    let data = &ctx.paths.dir;
    seat::claim(data, word, seat::var).context("refused: stop here and do nothing")?;
    for _ in 0..60 {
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
    bail!("the host did not seat this chat: stop here and do nothing")
}

/// Prints what the host says until the move ends.
async fn watch(data: &Path, mut printed: usize) -> Result<()> {
    let began = tokio::time::Instant::now();
    loop {
        let said = seat_move::said(data);
        if let Some(new) = said.get(printed..).filter(|s| !s.is_empty()) {
            print!("{new}");
            printed = said.len();
            if new.contains(seat_move::GAVE_UP) {
                bail!("the host gave up: see above");
            }
        }
        match seat::read(data) {
            Read::Missing => return Ok(()),
            Read::Seat(Seat {
                at: At::Seated { .. },
                ..
            }) => return Ok(()),
            Read::Unreadable(why) => bail!("{why}"),
            Read::Seat(s) if began.elapsed() > WATCH => bail!(
                "still under way ({:?}): the host goes on by itself; see `agent-fleet doctor`",
                s.at
            ),
            Read::Seat(_) => tokio::time::sleep(Duration::from_secs(1)).await,
        }
    }
}

/// The move is a person's: it gives a chat full access, and T3 Code itself asks nobody.
fn person_at_a_terminal() -> Result<()> {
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

/// Where the T3 Code app's server answers. A server started from a terminal pane hands that
/// pane's mark to every chat, which then is never the coordinator.
fn server_url() -> Result<String> {
    let file = crate::tmpdir::home()
        .context("no home directory")?
        .join(".t3/userdata/server-runtime.json");
    let text = std::fs::read_to_string(&file)
        .context("T3 Code is not running: open it, then run this again")?;
    let runtime: serde_json::Value = serde_json::from_str(&text)?;
    let marked = runtime["pid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())
        .and_then(crate::platform::environ)
        .is_some_and(|env| {
            env.split(|b| *b == 0).any(|entry| {
                PANE_MARKS.iter().any(|mark| {
                    entry
                        .strip_prefix(mark.as_bytes())
                        .is_some_and(|rest| rest.starts_with(b"=") && rest.len() > 1)
                })
            })
        });
    if marked {
        bail!("T3 Code was started from a terminal pane: quit it and start it outside one");
    }
    runtime["origin"]
        .as_str()
        .map(String::from)
        .with_context(|| format!("{}: no server address", file.display()))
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

/// A token the host reads the chat with. It may not write to it.
async fn mint(t3: &PathBuf, file: &Path) -> Result<()> {
    let out = tokio::process::Command::new(t3)
        .args([
            "auth",
            "session",
            "issue",
            "--subject",
            "mcp-client",
            "--token-only",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .with_context(|| format!("start {}", t3.display()))?;
    if !out.status.success() {
        bail!(
            "`t3` gave no token: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let mut written = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(file)
        .with_context(|| format!("write {}", file.display()))?;
    written.write_all(&out.stdout)?;
    Ok(())
}

/// Whether #2215 is putting this coordinator right just now.
fn crash_return_under_way(data: &Path, root: &str) -> bool {
    let text = std::fs::read(data.join("right.json")).unwrap_or_default();
    let stages: std::collections::BTreeMap<String, Stage> =
        serde_json::from_slice(&text).unwrap_or_default();
    root.ends_with(COORDINATOR)
        && matches!(
            stages.get(root),
            Some(Stage::Due { .. } | Stage::Running { .. })
        )
}
