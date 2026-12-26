//! `found --take` and `found --release` (#2193): a chat of T3 Code becomes an agent of the
//! fleet on the person's yes, and is given back. Both only write the file of taken chats
//! (`mux/taken.rs`); the host lists the chat, records the adoption and sees it go.

use std::path::Path;
use std::time::Duration;

use crate::cli::FoundChange;
use crate::mux::Chat;
use crate::mux::taken::{self, Chat as Taken};
use crate::state::AskState;
use crate::tell::MailState;
use crate::*;

/// The answer of a card that lets chats be taken in.
const YES: &str = "Take them in";
/// How long `--take` waits for the host, which reads its panes every 30 s.
const WAIT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 75 });

/// What the card names for one chat: every part of the yes.
struct Line<'a> {
    id: &'a str,
    started: &'a str,
    name: &'a str,
    repo: &'a str,
    profile: &'a str,
    lead: &'a str,
}

impl Line<'_> {
    fn text(&self) -> String {
        let Line {
            id,
            started,
            name,
            repo,
            profile,
            lead,
        } = self;
        format!("take {id} started {started} as {name} repo {repo} profile {profile} lead {lead}")
    }
}

/// Whether the person said yes to `line` on `card`. Only their own answer to the newest card
/// that names the chat counts: not an agent's, not words written down on a withdrawn card.
fn said_yes(s: &State, card: &str, line: &Line) -> Result<()> {
    let text = line.text();
    let Some(AskState::Answered(a)) = s.asks.get(card) else {
        bail!("card {card} is not answered");
    };
    if a.by.is_some() || a.ask.addressee.is_some() {
        bail!("card {card} was not answered by the person");
    }
    if a.answer != YES {
        bail!("card {card} was answered {:?}, not {YES:?}", a.answer);
    }
    let lines = |ask: &crate::state::Ask| {
        let context = ask.context.clone().unwrap_or_default();
        format!("{}\n{context}", ask.question)
    };
    let names = |ask: &crate::state::Ask| {
        lines(ask)
            .lines()
            .any(|l| l.trim().trim_start_matches("- ") == text)
    };
    if !names(&a.ask) {
        bail!("card {card} does not hold this line:\n{text}");
    }
    let chat = format!("take {} ", line.id);
    if let Some((newer, _)) = s
        .asks
        .iter()
        .find(|(_, x)| x.ask().since > a.ask.since && lines(x.ask()).contains(&chat))
    {
        bail!("card {card} is older than card {newer}, which names the same chat");
    }
    Ok(())
}

/// The chat as it is now, if it is one that may be taken: still there, the same one, not the
/// fleet's own, not the seated one, not taken already.
fn takeable<'a>(
    listed: &'a [Chat],
    own: &[(String, String)],
    data_dir: &Path,
    id: &str,
    started: &str,
) -> Result<&'a Chat> {
    if own.iter().any(|(t, _)| t == id) {
        bail!("chat {id} is one the fleet started");
    }
    let seated = matches!(
        crate::seat::read(data_dir),
        crate::seat::Read::Seat(crate::seat::Seat {
            at: crate::seat::At::Seated { thread, .. },
            ..
        }) if thread == id
    );
    if seated {
        bail!("chat {id} is the coordinator's");
    }
    let Some(chat) = listed.iter().find(|c| c.id == id) else {
        bail!("T3 Code lists no chat {id}");
    };
    if !takes_in(&chat.program) {
        bail!("chat {id} is listed only: {LISTED_ONLY}");
    }
    let at: DateTime<Utc> = started
        .parse()
        .with_context(|| format!("--started {started:?} is no time"))?;
    if chat.since != Some(at) {
        bail!("chat {id} changed since it was proposed: propose it again");
    }
    Ok(chat)
}

/// `taken::chat_marked` of this machine's processes.
pub(super) fn marked(procs: &crate::scan::Procs, program: &str, thread: &str) -> bool {
    let processes = procs.0.iter().map(|(&pid, p)| (pid, p.name.as_str()));
    taken::chat_marked(processes, program, thread, crate::scan::env_value)
}

/// Why a chat of an untried program is not taken in.
pub(super) const LISTED_ONLY: &str = "taking in a chat of its program was not tried";

/// Whether a chat of `program` may be taken in (`Program::takes_in`).
pub(super) fn takes_in(program: &str) -> bool {
    crate::program::Program::of(program).is_some_and(|p| p.takes_in)
}

pub(crate) async fn take(ctx: &Ctx, change: &FoundChange) -> Result<()> {
    let need = |v: &Option<String>| v.clone().context("an option of --take is missing");
    let (id, started) = (need(&change.take)?, need(&change.started)?);
    let (name, repo) = (need(&change.name)?, need(&change.repo)?);
    let (profile, lead) = (need(&change.profile)?, need(&change.lead)?);
    let card = need(&change.card)?;
    let here = ctx.host_name();
    let client = ctx.client()?;
    let s = client.state().await?;
    let line = Line {
        id: &id,
        started: &started,
        name: &name,
        repo: &repo,
        profile: &profile,
        lead: &lead,
    };
    said_yes(&s, &card, &line)?;
    let session = match &change.session {
        Some(session) => session.clone(),
        None => lead
            .strip_prefix(&format!("agent:{here}/"))
            .and_then(|rest| rest.split_once('/'))
            .map(|(session, _)| session.to_string())
            .context("the lead is not of this machine: pass --session")?,
    };
    let agent = format!("agent:{here}/{session}/{name}");
    if !crate::event::is_agent_id(&agent) || name == "coordinator" {
        bail!("{name:?} is no name for an agent");
    }
    if s.agents.contains_key(&agent) || s.spawn_of(&agent).is_some() {
        bail!("an agent was named {name} already: choose another name and propose it again");
    }
    if !s.lead_or_root(&lead) {
        bail!("{lead} is no lead");
    }
    let dir = crate::fleet_config::machine_dir(&ctx.cli.instance)
        .context("this machine has no fleet.toml")?;
    let t3 = mux::t3_settings(&dir, &ctx.paths.dir)?
        .context("this machine's fleet.toml has no [t3code] table")?;
    let (url, token_file) = (t3.url.clone(), t3.token_file.clone());
    let chats = crate::mux::T3Code::new(t3, &ctx.cli.instance)?
        .chats()
        .await?;
    let chat = takeable(&chats.listed, &chats.own, &ctx.paths.dir, &id, &started)?;
    if let Some(procs) = crate::scan::table_wait().await
        && marked(&procs, &chat.program, &chat.id)
    {
        bail!("chat {id} is not taken in: {}", crate::seat::MARKED_CHAT);
    }
    let folder = chat.folder.clone().context("the chat has no folder")?;
    let found = crate::fleet_config::slug_of(Path::new(&folder));
    if !found.is_some_and(|f| f.eq_ignore_ascii_case(&repo)) {
        bail!("the chat's folder is not a checkout of {repo}");
    }
    let served = s
        .hosts
        .values()
        .any(|h| h.repos.iter().any(|r| r.eq_ignore_ascii_case(&repo)));
    if !served {
        bail!("the fleet does not serve {repo}: connect it first, which is a question of its own");
    }
    let machine = crate::fleet_config::machine_dir(&ctx.cli.instance);
    let (fleet, file) = crate::fleet_config::load_in(Path::new(&folder), machine.as_deref())
        .context("the profile cannot be checked")?;
    if !fleet.profiles.contains_key(&profile) {
        bail!("{} has no profile {profile:?}", file.display());
    }
    let entry = Taken {
        name: name.clone(),
        session,
        program: chat.program.clone(),
        url,
        token_file,
        thread: id.clone(),
        repo: Some(repo.clone()),
        profile: Some(profile.clone()),
        lead: Some(lead.clone()),
        cwd: Some(folder),
    };
    taken::change(&ctx.paths.dir, |chats| {
        if let Some(c) = chats.iter().find(|c| c.thread == id || c.name == name) {
            bail!("taken already, as {}", c.name);
        }
        chats.push(entry);
        Ok(())
    })?;
    let adopted = Known::AgentAdopted(crate::event::AgentAdopted {
        agent: agent.clone(),
        repo,
        profile,
        worktree: None,
        branch: None,
        lead: Some(lead),
    });
    let actor = Actor {
        kind: ActorKind::Host,
        id: format!("host:{here}"),
    };
    let asked = Envelope::new(actor, &ctx.cli.project, adopted).into_event();
    let began = std::time::Instant::now();
    loop {
        if let Ok(s) = client.state().await
            && settled(&s, &asked, &ctx.paths.dir, &agent, &name)?
        {
            println!("{name} is taken in. It goes on as it is; the fleet never closes it.");
            return Ok(());
        }
        if began.elapsed() >= WAIT {
            println!(
                "{name} is written down; its host has not recorded it yet and will, once it \
                 runs and reaches the hub."
            );
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Whether the adoption `asked` is in the log. Only a refusal by the hub takes the entry of
/// `name` out again: the host writes the adoption at each pass, so silence is no reason.
fn settled(
    s: &State,
    asked: &crate::event::Event,
    data_dir: &Path,
    agent: &str,
    name: &str,
) -> Result<bool> {
    if s.adopted(agent) {
        return Ok(true);
    }
    if s.agents.contains_key(agent)
        && let Some(why) = s.refuses_adoption(asked)
    {
        taken::change(data_dir, |chats| {
            chats.retain(|c| c.name != name);
            Ok(())
        })?;
        bail!("the hub does not take {name} in: {why}. Its entry is taken out again.");
    }
    Ok(false)
}

pub(crate) async fn release(ctx: &Ctx, name: &str) -> Result<()> {
    let mut gone = None;
    taken::change(&ctx.paths.dir, |chats| {
        let at = chats.iter().position(|c| c.name == name);
        gone = Some(chats.remove(at.with_context(|| format!("no taken chat is named {name}"))?));
        Ok(())
    })?;
    println!("{name} is given back. Its chat, window and folder are as they were.");
    let Some(chat) = gone else { return Ok(()) };
    let agent = format!("agent:{}/{}/{name}", ctx.host_name(), chat.session);
    // What waits for it is not sent any more. The chat is given back whatever comes of this.
    if let Err(e) = tell_senders(ctx, &agent, name).await {
        println!("Those whose tells still waited for it were not all told: {e:#}");
    }
    Ok(())
}

/// Tells each agent that waits for `agent` to read something that it has left. A sender that is
/// no agent reads no tell; one refused write does not keep the others from hearing.
async fn tell_senders(ctx: &Ctx, agent: &str, name: &str) -> Result<()> {
    let state = ctx.client()?.state().await?;
    let me = ctx.me().await?;
    let mut failed = Ok(());
    for m in state.mail.values() {
        if m.msg.to != agent || !m.queued() || !crate::event::is_agent_id(&m.msg.from) {
            continue;
        }
        // One already in the chat was not lost with it.
        let fate = match m.state() {
            MailState::Delivered { .. } => "was put into its chat and is not marked read",
            _ => "is not delivered",
        };
        let text = format!(
            "{name} has left the fleet; your {} to it {fate}.",
            m.msg.kind
        );
        let told = Known::MsgSent(crate::event::MsgSent {
            to: m.msg.from.clone(),
            kind: "INFO".into(),
            reference: m.msg.reference.clone(),
            text,
            closes: Vec::new(),
            group: None,
        });
        let sent = ctx.write(Envelope::new(me.clone(), &ctx.cli.project, told));
        if let Err(e) = sent.await {
            failed = Err(e);
        }
    }
    failed
}

#[cfg(test)]
mod tests;
