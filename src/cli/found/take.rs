//! `found --propose`, `--take` and `--release` (#2193): the card that asks the person, a chat of
//! T3 Code made an agent of the fleet on their yes, and given back. The last two only write the
//! file of taken chats (`mux/taken.rs`); the host lists the chat, records the adoption and sees
//! it go.

use std::path::Path;
use std::time::Duration;

use crate::cli::FoundChange;
use crate::event::AskRaised;
use crate::mux::Chat;
use crate::mux::taken::{self, Chat as Taken};
use crate::state::AskState;
use crate::tell::MailState;
use crate::*;

/// The answer of a card that lets chats be taken in.
const YES: &str = "Take them in";
/// What the person is told on the card, before their yes, with `release` of them: a card without
/// each of these lines lets nothing be taken in, so no proposer words it for them.
fn says(instance: &str, host: &str) -> [String; 4] {
    let fleet = match instance {
        "default" => String::new(),
        named => format!("--instance {named} "),
    };
    [
        "The fleet will write into each chat named here: one short line, when it is at rest, to \
         say that a message waits. If a question opens in that very moment, T3 Code may take the \
         line as your answer."
            .into(),
        "Each chat then works as an agent of the fleet, under its new name: it reads messages of \
         other agents, may act on them, and writes to them. A chat that asks before commands \
         still asks you. A chat with full access does not ask: a message can then lead it to run \
         commands."
            .into(),
        "The fleet does not stop, close or clean up these chats, and does not change what they \
         may do. Another chat is taken in only with another yes from you."
            .into(),
        format!("To take a chat out again, on {host}: agent-fleet {fleet}found --release <name>"),
    ]
}

/// Which chat it is, by what T3 Code's list shows: the start of its line on the card. Both parts
/// are foreign text: nothing hidden, no link, cut short, and behind a quote sign, so that no title
/// stands as a line of the card's own. `--take` does not look at it: a chat may be renamed.
fn called(chat: &Chat) -> String {
    let shown = |text: &str, most: usize| {
        let plain: String = text
            .chars()
            .map(|c| match crate::state::is_hidden_char(c) {
                true => ' ',
                false => c,
            })
            .collect();
        let unlinked = plain.replace("://", ": //").replace('#', "# ");
        unlinked.chars().take(most).collect::<String>()
    };
    let title = chat.title.as_deref();
    let title = title.map_or("(no title)".into(), |t| shown(t, 60));
    let folder = chat.folder.as_deref().map(Path::new);
    let folder = folder.and_then(|f| f.file_name()).and_then(|f| f.to_str());
    format!(
        "\"{title}\" in {}",
        folder.map_or("no folder".into(), |f| shown(f, 40))
    )
}

/// The end of a chat's line on the card, which `--take` looks for: its name, and what T3 Code says
/// it asks before doing, never a guess.
fn way(name: &str, mode: Option<&str>) -> String {
    let way = match mode {
        Some("approval-required") => "asks before commands".into(),
        Some("full-access") => "full access".into(),
        Some(other) => {
            format!("access not known (T3 Code says {other:?}): it may run commands without asking")
        }
        None => "access not known: it may run commands without asking".into(),
    };
    format!("its name in the fleet: {name}, {way}")
}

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

/// One `--chat` of `--propose`: the six parts of a line, apart by spaces.
fn parse(chat: &str) -> Result<Line<'_>> {
    let parts: Vec<&str> = chat.split_whitespace().collect();
    let [id, started, name, repo, profile, lead] = parts[..] else {
        bail!("--chat {chat:?} is not `<id> <started> <name> <owner/repo> <profile> <lead>`");
    };
    Ok(Line {
        id,
        started,
        name,
        repo,
        profile,
        lead,
    })
}

/// The card that asks the person about `chats`: what they read first (a line for each chat, then
/// `says`), and last the lines `--take` looks for.
fn card(chats: &[(Line, String, String)], says: &[String]) -> AskRaised {
    let context: Vec<String> = chats
        .iter()
        .map(|(_, called, way)| format!("{called}, {way}"))
        .chain(says.iter().cloned())
        .chain(["For the program, nothing to read:".into()])
        .chain(chats.iter().map(|(line, ..)| line.text()))
        .map(|l| format!("- {l}"))
        .collect();
    AskRaised {
        goal_yes: None,
        question: match chats.len() {
            1 => "Take this chat into the fleet?".into(),
            n => format!("Take these {n} chats into the fleet?"),
        },
        options: vec![YES.into(), "Leave them".into()],
        recommendation: None,
        context: Some(context.join("\n")),
        cause: None,
        note_options: vec![],
        not_urgent: false,
        lead: None,
        reference: None,
        rule: Some("a chat joins the fleet only on your yes".into()),
        why: Some("These are your own chats, which the fleet did not start.".into()),
        addressee: None,
        passes: vec![],
        merge_yes: None,
        builds: None,
    }
}

/// The chats T3 Code lists now, and the server and token they were read with.
async fn listed(ctx: &Ctx) -> Result<(crate::mux::Chats, String, std::path::PathBuf)> {
    let dir = crate::fleet_config::machine_dir(&ctx.cli.instance)
        .context("this machine has no fleet.toml")?;
    let t3 = mux::t3_settings(&dir, &ctx.paths.dir)?
        .context("this machine's fleet.toml has no [t3code] table")?;
    let (url, token_file) = (t3.url.clone(), t3.token_file.clone());
    let chats = crate::mux::T3Code::new(t3, &ctx.cli.instance)?
        .chats()
        .await?;
    Ok((chats, url, token_file))
}

/// What a chat would be taken in as.
struct Vetted<'a> {
    chat: &'a Chat,
    session: String,
    agent: String,
    folder: String,
}

/// Everything about `line` that does not wait for the person's answer. `--propose` and `--take`
/// both ask it, so nobody is asked about a chat that is refused right after.
fn vet<'a>(
    ctx: &Ctx,
    s: &State,
    now: &'a crate::mux::Chats,
    procs: Option<&crate::scan::Procs>,
    session: Option<&str>,
    line: &Line,
) -> Result<Vetted<'a>> {
    let Line {
        id,
        started,
        name,
        repo,
        profile,
        lead,
    } = *line;
    let here = ctx.host_name();
    let session = match session {
        Some(session) => session.to_string(),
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
    if !s.lead_or_root(lead) {
        bail!("{lead} is no lead");
    }
    if let taken::Read::Chats(taken) = taken::read(&ctx.paths.dir)
        && let Some(c) = taken.iter().find(|c| c.thread == id || c.name == name)
    {
        bail!("taken already, as {}", c.name);
    }
    let chat = takeable(&now.listed, &now.own, &ctx.paths.dir, id, started)?;
    unmarked(procs, chat)?;
    let folder = chat.folder.clone().context("the chat has no folder")?;
    let found = crate::fleet_config::slug_of(Path::new(&folder));
    if !found.is_some_and(|f| f.eq_ignore_ascii_case(repo)) {
        bail!("the chat's folder is not a checkout of {repo}");
    }
    let served = s
        .hosts
        .values()
        .any(|h| h.repos.iter().any(|r| r.eq_ignore_ascii_case(repo)));
    if !served {
        bail!("the fleet does not serve {repo}: connect it first, which is a question of its own");
    }
    let machine = crate::fleet_config::machine_dir(&ctx.cli.instance);
    let (fleet, file) = crate::fleet_config::load_in(Path::new(&folder), machine.as_deref())
        .context("the profile cannot be checked")?;
    if !fleet.profiles.contains_key(profile) {
        let has: Vec<_> = fleet.profiles.keys().map(String::as_str).collect();
        let has = has.join(", ");
        bail!(
            "{} has no profile {profile:?}; it has: {has}",
            file.display()
        );
    }
    Ok(Vetted {
        chat,
        session,
        agent,
        folder,
    })
}

/// Raises the card for `chats` under `task`: always to the person, never to a lead.
pub(crate) async fn propose(
    ctx: &Ctx,
    task: &str,
    chats: &[String],
    session: Option<&str>,
) -> Result<()> {
    let lines = chats.iter().map(|c| parse(c)).collect::<Result<Vec<_>>>()?;
    for (at, line) in lines.iter().enumerate() {
        let same = |other: &Line| other.id == line.id || other.name == line.name;
        if lines[..at].iter().any(same) {
            bail!(
                "the chat {} or the name {} is there twice",
                line.id,
                line.name
            );
        }
    }
    let s = ctx.client()?.state().await?;
    let (now, ..) = listed(ctx).await?;
    let procs = crate::scan::table_wait().await;
    let mut asked = Vec::new();
    for line in lines {
        let chat = vet(ctx, &s, &now, procs.as_ref(), session, &line)?.chat;
        let (called, way) = (called(chat), way(line.name, chat.mode.as_deref()));
        asked.push((line, called, way));
    }
    let body = card(&asked, &says(&ctx.cli.instance, &ctx.host_name()));
    let context = body.context.as_deref().unwrap_or_default();
    if let Some(why) = crate::cli::tasks::wall_of_text(context) {
        bail!("{why}");
    }
    ctx.task_event(task, Known::AskRaised(body)).await?;
    Ok(())
}

/// Whether the person said yes to `line` on `card`. Only their own answer to the newest card
/// that names the chat counts: not an agent's, not words written down on a withdrawn card.
fn said_yes(s: &State, card: &str, line: &Line, says: &[String], way: &str) -> Result<()> {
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
    let text_of = lines(&a.ask);
    let on_card = text_of.lines().map(|l| l.trim().trim_start_matches("- "));
    let holds = |want: &str| on_card.clone().any(|l| l == want);
    if !holds(&text) {
        bail!("card {card} does not hold this line:\n{text}");
    }
    // A chat's line is its title, which may change, and then `way`.
    let end = format!(", {way}");
    let named = on_card
        .clone()
        .any(|l| l.starts_with('"') && l.ends_with(&end));
    let missing = says.iter().map(String::as_str).find(|m| !holds(m));
    if let Some(missing) = missing.or((!named).then_some(way)) {
        bail!("card {card} does not say this, so propose anew with --propose:\n{missing}");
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

/// Refuses a chat whose program carries a pane's mark, where the processes can be read.
fn unmarked(procs: Option<&crate::scan::Procs>, chat: &Chat) -> Result<()> {
    if procs.is_some_and(|p| marked(p, &chat.program, &chat.id)) {
        bail!(
            "chat {} is not taken in: {}",
            chat.id,
            crate::seat::MARKED_CHAT
        );
    }
    Ok(())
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
    let (chats, url, token_file) = listed(ctx).await?;
    let procs = crate::scan::table_wait().await;
    let session = change.session.as_deref();
    let Vetted {
        chat,
        session,
        agent,
        folder,
    } = vet(ctx, &s, &chats, procs.as_ref(), session, &line)?;
    // The yes holds for the chat as the card said it: one that now asks for less is asked again.
    let says = says(&ctx.cli.instance, &here);
    let way = way(&name, chat.mode.as_deref());
    said_yes(&s, &card, &line, &says, &way)?;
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
    let waiting: Vec<_> = state
        .mail
        .values()
        .filter(|m| m.msg.to == agent && m.queued() && crate::event::is_agent_id(&m.msg.from))
        .collect();
    if waiting.is_empty() {
        return Ok(());
    }
    // The person, in a terminal of their own, is written as this machine.
    let me = crate::cli::teardown::asker(ctx).await?;
    let mut failed = Ok(());
    for m in waiting {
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
            answer_by: None,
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
