//! Tells: `tell` (ring an agent's doorbell), `broadcast` (tell an audience), `read` (read and
//! ack your own tells) and `sent` (where each of your tells is).

use crate::*;

/// The text of a report-kind tell `me` sends. With unread tells it is refused (`Err` holds them,
/// one per line) unless `force`, which records them in the text so the lead sees it.
fn report_text(
    s: &State,
    me: &str,
    kind: &str,
    text: String,
    force: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<String, String> {
    let mail = s.unread_for(me, now);
    if !TellKind::parse(&kind.trim().to_ascii_uppercase()).is_report() || mail.is_empty() {
        return Ok(text);
    }
    if !force {
        let lines: Vec<String> = mail
            .iter()
            .map(|(id, m)| crate::tell::mail_line(id, &s.sender(&m.from, now), m))
            .collect();
        return Err(lines.join("\n"));
    }
    let tells: Vec<String> = mail
        .iter()
        .map(|(_, m)| format!("{} {} from {}", m.kind, m.reference, s.sender(&m.from, now)))
        .collect();
    let plural = if tells.len() == 1 { "" } else { "s" };
    Ok(format!(
        "{text} [forced past {} unread tell{plural}: {}]",
        tells.len(),
        tells.join(", ")
    ))
}

/// `agent-fleet read`'s acks: one `msg.read` from `me` per tell `unread_for` shows it.
pub(crate) fn read_acks(
    s: &State,
    me: &Actor,
    project: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<Envelope<Known>> {
    s.unread_for(&me.id, now)
        .into_iter()
        .map(|(id, _)| {
            let mut ack = read_ack(me, project, id);
            // One time for all of them: `read --again` shows a whole read by it (#2247).
            ack.ts = now;
            ack
        })
        .collect()
}

/// How many read tells `read --again` shows, more when one read marked more.
const AGAIN: usize = 30;

/// The last line of `read`: every tell it has just marked, so that output cut to its end still
/// names them (#2247). `None` when it marked none.
fn marked_line(marked: &[String]) -> Option<String> {
    let (tells, them) = match marked.len() {
        0 => return None,
        1 => ("tell", "it"),
        _ => ("tells", "them"),
    };
    Some(format!(
        "marked read: {} {tells}: {}. See {them} again: agent-fleet read --again",
        marked.len(),
        marked.join(", ")
    ))
}

/// The tells `me` read, oldest first with when each was read: by the state, and by `spooled`,
/// the reads the hub has not got (`(tell, when)`). The last [`AGAIN`], and every one read at the
/// same time as the earliest of those, so one `read` is never shown in part.
fn read_tells<'a>(
    s: &'a State,
    me: &str,
    spooled: &[(String, chrono::DateTime<chrono::Utc>)],
) -> Vec<(&'a String, &'a crate::state::Msg)> {
    let me = s.current(me);
    let mut read: Vec<_> = s
        .mail
        .iter()
        .filter_map(|(id, mail)| {
            let at = match mail.state() {
                crate::tell::MailState::Read { by, at } if s.current(by) == me => *at,
                _ => spooled.iter().find(|(tell, _)| tell == id)?.1,
            };
            Some((at, mail.msg.since, id, &mail.msg))
        })
        .collect();
    read.sort_by_key(|r| (r.0, r.1, r.2));
    if let Some(first) = read.len().checked_sub(AGAIN) {
        let cut = read[first].0;
        read.retain(|r| r.0 >= cut);
    }
    read.into_iter().map(|(_, _, id, m)| (id, m)).collect()
}

/// The `msg.read`s of `me` in the spool at `path`: `(tell, when)`.
fn spooled_reads(path: &std::path::Path, me: &str) -> Vec<(String, chrono::DateTime<chrono::Utc>)> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<crate::event::Event>(l).ok())
        .filter(|e| e.actor.id == me)
        .filter_map(|e| match e.body {
            crate::event::Body::Known(Known::MsgRead(_)) => Some((e.re?, e.ts)),
            _ => None,
        })
        .collect()
}

/// `read --again`: it writes nothing.
async fn read_again(ctx: &Ctx, me: &Actor) -> Result<()> {
    let spooled = spooled_reads(&ctx.paths.spool(), &me.id);
    // Said before the state is asked for: with the hub away there may be none to show.
    if !spooled.is_empty() {
        println!(
            "the hub has not got {} msg.read yet (spooled, replays on the next write): {}",
            spooled.len(),
            spooled
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    let state = ctx.state_to_show().await?;
    let read = read_tells(&state, &me.id, &spooled);
    if read.is_empty() && spooled.is_empty() {
        println!("no read tells in the last 24 h");
    }
    let dir = files::received(&ctx.paths.dir);
    for (id, m) in read {
        let mut m = m.clone();
        m.text = files::named(&dir, &m.text, chrono::Utc::now());
        let from = state.sender(&m.from, chrono::Utc::now());
        println!("{}", crate::tell::mail_line(id, &from, &m));
    }
    Ok(())
}

/// `me`'s `msg.read` of tell `id`.
pub(crate) fn read_ack(me: &Actor, project: &str, id: &str) -> Envelope<Known> {
    Envelope::new(me.clone(), project, Known::MsgRead(MsgRead {})).re(id)
}

/// Acks the tells `hook unread` handed `me` that the session shows by now (#1270), so a command
/// run right after them does not count them as unread. Prints nothing.
async fn ack_shown(ctx: &Ctx, me: &Actor) -> Result<()> {
    for id in crate::shown::take(&crate::signal::handed_file(&ctx.paths, &me.id)) {
        ctx.client()?
            .write(&read_ack(me, &ctx.cli.project, &id))
            .await?;
    }
    Ok(())
}

/// The `msg.sent.to` of `tell <agent>`: `coordinator` while an up agent holds the role, else an
/// up agent. A message to anyone else would sit undelivered, so it is refused here instead.
fn tell_to(s: &State, agent: &str) -> Result<String> {
    if agent == COORDINATOR {
        if s.coordinator().is_none() {
            if s.new_chat_refused(chrono::Utc::now()) {
                bail!("not sent: {}", crate::state::AWAY_NEW_REFUSED);
            }
            // The coordinator's chat asks before it has taken the role (#2227).
            let asking = s.agents.values().any(|a| {
                a.state == AgentState::Blocked && a.pane.as_deref() == Some(crate::mux::SEAT_PANE)
            }) || s
                .hosts
                .values()
                .any(|h| h.away.as_deref() == Some(crate::state::AWAY_NEW_CHAT));
            if asking {
                bail!(
                    "not sent: the new coordinator waits for the person's yes in its chat in T3 Code and has not taken the role yet; tell again once it has"
                );
            }
            bail!(
                "nobody holds the coordinator role: no agent that is up declared root-coordinator (`agent-fleet role me root-coordinator`)"
            );
        }
        return Ok(COORDINATOR.into());
    }
    if !agent.starts_with("agent:") {
        return up_named(s, agent);
    }
    let agent = s.current(agent);
    let now = chrono::Utc::now();
    if let Some(told) = s.told_by_another_hub(now).iter().find(|m| m.from == agent) {
        bail!(
            "{agent} is of another hub: this hub has no way to it. Answer with a comment on the issue its tell named ({})",
            told.reference
        );
    }
    if !s.agents.contains_key(agent) {
        bail!("{agent} is not up; nothing would deliver the message (see `agent-fleet ps`)");
    }
    Ok(agent.into())
}

/// `tell peer:<hub>/<name>`: this hub sends it over its link and says whether the other one
/// took it. Never spooled: with no link it is refused.
async fn tell_peer(
    ctx: &Ctx,
    to: &str,
    kind: &str,
    reference: &str,
    text: &str,
    answers: Option<&str>,
) -> Result<()> {
    let body = serde_json::json!({
        "actor": ctx.me().await?,
        "project": ctx.cli.project,
        "to": to,
        "kind": kind,
        "ref": reference,
        "text": text,
        "answers": answers,
    });
    let sent = ctx.client()?.post_json("/peer/tell", &body).await?;
    let id = sent["id"].as_str().unwrap_or_default();
    println!("msg.sent {id}: {to} has it on its hub; `agent-fleet sent` shows how far it gets");
    Ok(())
}

/// What `tell <short name>` says when an agent of another hub by that name told `me`: the tell
/// goes to the one here (`to`), and this names the other (#2634).
fn other_of_the_name(
    s: &State,
    me: &str,
    agent: &str,
    to: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<String> {
    if agent.starts_with("agent:") {
        return None;
    }
    let me = s.current(me);
    let other = s
        .told_by_another_hub(now)
        .into_iter()
        .find(|m| short(&m.from) == agent && s.recipient(&m.to) == Some(me))?;
    Some(format!(
        "{agent} is this hub's ({}); {} of another hub told you too, and this does not reach it",
        s.recipient(to).unwrap_or(to),
        other.from
    ))
}

/// `tell human:board DONE press:<press>`: the report on a board task (#1902, #2884).
/// The hub says who may, and for which task.
async fn answer_board(ctx: &Ctx, kind: &str, reference: &str, text: &str) -> Result<()> {
    let e = Envelope::new(
        ctx.me().await?,
        &ctx.cli.project,
        Known::MsgSent(MsgSent {
            to: event::BOARD_ACTOR.into(),
            kind: kind.to_string(),
            reference: reference.to_string(),
            text: text.to_string(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        }),
    );
    let (_, queued) = ctx.write_queued(e).await?;
    println!("{}", board_said(reference, queued));
    Ok(())
}

fn board_said(reference: &str, queued: bool) -> String {
    match queued {
        false => format!("answered {reference} on the board"),
        true => format!(
            "queued: {reference} is not answered on the board yet. It is sent with your next write; a hub that refuses it then does not show it"
        ),
    }
}

pub(crate) async fn read(ctx: &Ctx) -> Result<()> {
    let Cmd::Read { again } = &ctx.cli.cmd else {
        unreachable!()
    };
    let me = ctx.me().await?;
    if *again {
        return read_again(ctx, &me).await;
    }
    // Reading marks the tells as read: a write (#2619).
    if let Some(why) = crate::whose::refusal() {
        bail!(why);
    }
    ack_shown(ctx, &me).await?;
    let mut state = ctx.state_to_show().await?;
    let now = chrono::Utc::now();
    let waiting = files::localize_mail(
        &ctx.client()?,
        &files::received(&ctx.paths.dir),
        &mut state,
        &me.id,
        sweep::real_fs,
        now,
    )
    .await;
    let mail = state.unread_for(&me.id, now);
    if mail.is_empty() {
        println!("no unread tells");
    }
    for (id, m) in &mail {
        println!(
            "{}",
            crate::tell::mail_line(id, &state.sender(&m.from, now), m)
        );
    }
    let mine = state.current(&me.id);
    let waiting_there: Vec<_> = state
        .across()
        .into_iter()
        .filter(|(_, p)| p.outgoing() && p.unanswered() && state.current(&p.from) == mine)
        .collect();
    if !waiting_there.is_empty() {
        println!("asked of another hub, not answered:");
        for (id, p) in waiting_there {
            print!("{}", ui::peer_line(id, p, now));
        }
    }
    // One whose file is still to come stays unread: its ring brings the path.
    let mut marked = Vec::new();
    for ack in read_acks(&state, &me, &ctx.cli.project, now) {
        if ack.re.as_ref().is_some_and(|id| waiting.contains(id)) {
            continue;
        }
        let name = ack.re.as_ref().and_then(|id| state.mail.get(id)).map(|m| {
            let m = &m.msg;
            format!("{} {} {}", state.sender(&m.from, now), m.kind, m.reference)
        });
        // A refused write ends the command: those marked before it are still named.
        ctx.write(ack)
            .await
            .with_context(|| marked_line(&marked).unwrap_or_else(|| "msg.read".into()))?;
        marked.extend(name);
    }
    if let Some(line) = marked_line(&marked) {
        println!("{line}");
    }
    Ok(())
}

pub(crate) async fn sent(ctx: &Ctx) -> Result<()> {
    let Cmd::Sent { across } = &ctx.cli.cmd else {
        unreachable!()
    };
    let now = chrono::Utc::now();
    if *across {
        // Everyone's: it needs no agent to ask as.
        print!("{}", ui::across(&ctx.state_to_show().await?, now));
        return Ok(());
    }
    let me = ctx.me().await?;
    let state = ctx.state_to_show().await?;
    print!("{}", ui::outbox(&state, &me.id, now));
    Ok(())
}

pub(crate) async fn broadcast(ctx: &Ctx) -> Result<()> {
    let Cmd::Broadcast {
        all,
        repo,
        holders,
        host,
        leads,
        kind,
        reference,
        text,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    let kind = &TellKind::named(kind)
        .map_err(anyhow::Error::msg)?
        .to_string();
    let audience = match (all, repo, holders, host, leads) {
        (true, None, None, None, false) => broadcast::Audience::All,
        (false, Some(r), None, None, false) => broadcast::Audience::Repo(r.clone()),
        (false, None, Some(h), host, false) => broadcast::Audience::Holders {
            resource: h.clone(),
            host: host.clone(),
        },
        (false, None, None, Some(h), false) => broadcast::Audience::Host(h.clone()),
        (false, None, None, None, true) => broadcast::Audience::Leads,
        _ => {
            bail!("name exactly one audience: --all, --repo, --holders [--host], --host or --leads")
        }
    };
    let (state, replica) = ctx.snapshot_state().await?;
    if let Some(note) = &replica {
        eprintln!("agent-fleet: {note}");
    }
    let me = ctx.me().await?;
    let checkouts = match crate::fleet_config::machine_dir(&ctx.cli.instance) {
        Some(d) => crate::fleet_config::registered(&d)?,
        None => Default::default(),
    };
    let out = broadcast::resolve(&state, &audience, &me.id, &checkouts);
    if out.to.is_empty() {
        bail!(
            "nobody to tell: no agent that is up matches {}{}",
            audience.via(),
            if out.skipped > 0 {
                format!(" (skipped {} outside the tree)", out.skipped)
            } else {
                String::new()
            }
        );
    }
    let said = text.join(" ");
    let via = audience.via();
    if me.kind == event::ActorKind::Agent && !broadcast::may_broadcast(&state, &me.id) {
        let Some(ask) =
            broadcast::forward(&state, &me.id, &via, out.to.len(), kind, reference, &said)
        else {
            bail!("no lead or coordinator to forward the proposed broadcast to");
        };
        let lead = ask.to.clone();
        ctx.write(Envelope::new(me, &ctx.cli.project, Known::MsgSent(ask)))
            .await?;
        println!(
            "not sent: only the coordinator and domain leads broadcast; proposed to {} as an ASK ({} agents, {via})",
            short(&lead),
            out.to.len()
        );
        return Ok(());
    }
    let group = ulid::Ulid::new().to_string();
    let letters = broadcast::letters(&out.to, &via, &me.id, kind, reference, &said, &group);
    let total = letters.len();
    let mut failed = Vec::new();
    for m in letters {
        let to = m.to.clone();
        if let Err(e) = ctx
            .write(Envelope::new(
                me.clone(),
                &ctx.cli.project,
                Known::MsgSent(m),
            ))
            .await
        {
            failed.push(format!("{} ({e:#})", short(&to)));
        }
    }
    if !failed.is_empty() {
        bail!(
            "broadcast {group}: {}/{total} written; failed: {}",
            total - failed.len(),
            failed.join(", ")
        );
    }
    let names = out
        .to
        .iter()
        .map(|a| short(a))
        .collect::<Vec<_>>()
        .join(", ");
    let skipped = if out.skipped == 0 {
        String::new()
    } else {
        format!("; skipped {} outside the tree", out.skipped)
    };
    println!("broadcast {group}: {total} agents ({via}): {names}{skipped}");
    Ok(())
}

/// Why a READY that names no `<owner/repo>#<pr>` is refused, with the right form (#1268): no
/// review would start for it, and nobody would be told. `repo` is the sender's own repository; it
/// fills the form in when `reference` gives the number and names that repository or none.
fn ready_unmatched(reference: &str, repo: Option<&str>) -> String {
    let named = reference.split_whitespace().find_map(|w| {
        let (name, n) = w.trim_matches(state::PUNCT).split_once('#')?;
        Some((name, n.parse::<u64>().ok()?))
    });
    let own = repo.and_then(|r| Some((r, r.split_once('/')?.1)));
    // Where `#<n>` is an issue, the form to use is `#pr<n>`.
    let mark = match own.and_then(|(slug, _)| crate::forge::remote_of(slug)) {
        Some(_) => "#pr",
        None => "#",
    };
    let form = match (named, own) {
        (Some((name, n)), Some((slug, short)))
            if name.is_empty()
                || name.eq_ignore_ascii_case(short)
                || state::names_a_task(name, slug) =>
        {
            format!("{slug}{mark}{n}")
        }
        (Some((_, n)), _) => format!("<owner/repo>{mark}{n}"),
        (None, _) => format!("<owner/repo>{mark}<pr>"),
    };
    format!(
        "READY refused: `{reference}` names no pull request, so no review would start; use `{form}` as the reference (work without a pull request: tell DONE)"
    )
}

/// The text of a READY of `<slug>#<pr>`, made to start its review at the PR's `head` on GitHub, or
/// why it is refused (#1268, #1316). The fold opens the review at the text's last full sha, so
/// when that is not the head (a short sha, or another commit named after it) the head is added at
/// the end. A text that never names the head is refused: its writer means another commit. `head`
/// is `None` when GitHub did not answer: any full sha passes, and the host checks it.
fn ready_text(slug: &str, pr: u64, said: &str, head: Option<&str>) -> Result<String, String> {
    let last = state::sha_of(said);
    let name = crate::forge::pr_name(slug, pr);
    let place = match crate::forge::remote_of(slug) {
        Some(_) => "the server",
        None => "GitHub",
    };
    let Some(head) = head.map(str::to_ascii_lowercase) else {
        return last.map(|_| said.to_string()).ok_or_else(|| {
            format!(
                "READY refused: its text holds no full commit sha (40 hex digits), so no review would start; tell `READY {name} <what is done> <full head sha>`"
            )
        });
    };
    if last.as_deref() == Some(head.as_str()) {
        return Ok(said.to_string());
    }
    let named = said
        .split_whitespace()
        .map(|w| w.trim_matches(state::PUNCT).to_ascii_lowercase())
        .any(|w| w.len() >= 7 && head.starts_with(&w));
    if named {
        return Ok(format!("{said} (head: {head})"));
    }
    Err(format!(
        "READY refused: its text does not name the PR's head, so the review would start at a wrong commit or at none. The head on {place} now is {head}: check that it is the commit you mean, then tell `READY {name} <what is done> {head}`"
    ))
}

/// `State::ready_owner` over the trees reported in the last day, not the whole log. `None` also
/// when the hub does not give them: the tell goes on.
async fn owner_of_ready(
    ctx: &Ctx,
    state: &state::State,
    slug: &str,
    pr: u64,
    me: &str,
    said: &str,
) -> Option<String> {
    if !state.lead_or_root(me) {
        return None;
    }
    let sha = state::sha_of(said)?;
    let since = chrono::Utc::now() - chrono::Duration::days(1);
    let events = ctx
        .client()
        .ok()?
        .events_of(&["worktree.state"], crate::room::cursor(state, since))
        .await
        .ok()?;
    let seen: Vec<_> = events
        .into_iter()
        .filter_map(|e| match e.body {
            event::Body::Known(Known::WorktreeState(w)) => Some(w),
            _ => None,
        })
        .collect();
    state
        .ready_owner(slug, pr, me, &sha, &seen)
        .map(str::to_string)
}

pub(crate) async fn tell(ctx: &Ctx) -> Result<()> {
    let Cmd::Tell {
        agent,
        kind,
        reference,
        text,
        force,
        goal,
        answers,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    // #456 point 8: only a listed kind goes out, in its wire spelling the fold compares.
    let kind = &TellKind::named(kind)
        .map_err(anyhow::Error::msg)?
        .to_string();
    if TellKind::parse(kind).is_report() {
        ack_shown(ctx, &ctx.me().await?).await?;
    }
    if goal.is_some() && TellKind::parse(kind) != TellKind::Go {
        bail!("--goal goes with GO");
    }
    // `-`: from the standard input, for words that must not pass through a shell (#2192).
    let text = crate::cli::chat::words_or_stdin(text.join(" "))?;
    if crate::agent_id::peer_of(agent).is_some() {
        if goal.is_some() || *force {
            bail!("--goal and --force do not go to another hub");
        }
        return tell_peer(ctx, agent, kind, reference, &text, answers.as_deref()).await;
    }
    if answers.is_some() {
        bail!("--answers goes with a tell to another hub");
    }
    if agent == event::BOARD_ACTOR {
        return answer_board(ctx, kind, reference, &text).await;
    }
    let (state, replica) = ctx.snapshot_state().await?;
    if let Some(note) = &replica {
        eprintln!("agent-fleet: {note}");
    }
    let mut to = tell_to(&state, agent)?;
    if let Some(why) = crate::cli::chat::refuses_call_off(&state, kind, reference) {
        bail!("{why}");
    }
    let mut said = text;
    let mut rerouted = false;
    {
        // An agent under a domain lead reports to it, not to the root (#803).
        let me = ctx.me().await?;
        if let Some(line) = other_of_the_name(&state, &me.id, agent, &to, chrono::Utc::now()) {
            eprintln!("agent-fleet: {line}");
        }
        if let Some(lead) = state.lead_route(&me.id, &to, kind, reference, chrono::Utc::now()) {
            rerouted = true;
            eprintln!(
                "agent-fleet: {kind} goes to your lead {}, not the root (a reply to the root, BLOCKED, ASK, QUESTION and ANSWER still go to the root)",
                short(&lead)
            );
            to = lead;
        }
    }
    {
        let me = ctx.me().await?;
        if me.kind == event::ActorKind::Agent
            && broadcast::is_loop(
                &state,
                &me.id,
                &to,
                kind,
                reference,
                &said,
                chrono::Utc::now(),
            )
        {
            let n = broadcast::LOOP_LIMIT;
            match broadcast::loop_forward(
                &state,
                &me.id,
                kind,
                reference,
                &said,
                chrono::Utc::now(),
            ) {
                Some(ask) => {
                    let lead = ask.to.clone();
                    ctx.write(Envelope::new(me, &ctx.cli.project, Known::MsgSent(ask)))
                        .await?;
                    println!(
                        "not sent: the same {kind} already went to {n} other agents; forwarded to {} as an ASK",
                        short(&lead)
                    );
                }
                None => println!(
                    "not sent: the same {kind} already went to {n} other agents and your lead was told; a broadcast is for them to send"
                ),
            }
            return Ok(());
        }
    }
    let busy = state
        .recipient(&to)
        .and_then(|r| state.agents.get(r))
        .is_some_and(|a| !matches!(a.state, AgentState::Idle | AgentState::Done));
    let recipient_queues = state
        .recipient(&to)
        .and_then(|r| state.agents.get(r))
        .is_some_and(|a| a.state == AgentState::Working && state::queues_input(a.kind.as_deref()));
    // A taken chat has no hook: what waits reaches it when it rests.
    let recipient_chat = state
        .recipient(&to)
        .and_then(|r| state.agents.get(r))
        .is_some_and(|a| a.pane.as_deref().is_some_and(crate::mux::taken_pane));
    // The seated chat at a question or a request of its own (#2227).
    let chat_asks = state
        .recipient(&to)
        .and_then(|r| state.agents.get(r))
        .is_some_and(|a| {
            a.state == AgentState::Blocked && a.pane.as_deref() == Some(crate::mux::SEAT_PANE)
        });
    let waiting = state.pending_for(&to).0 + 1;
    let me = ctx.me().await?;
    // Before the tell: a GO whose goal is refused is not sent.
    if let Some(g) = goal {
        let named = ctx.task_id(reference);
        let task = if state.tasks.contains_key(&named) {
            named
        } else {
            let to = state.recipient(&to).unwrap_or(&to);
            let mut own = (state.tasks.iter())
                .filter(|(_, t)| t.owner() == Some(to) && !t.state().is_terminal());
            match (own.next(), own.next()) {
                (Some((id, _)), None) => id.clone(),
                _ => bail!("--goal: {reference} names no task, and {to} has not exactly one"),
            }
        };
        super::goals::hang(ctx, &me, &task, &super::goals::goal_id(g)).await?;
    }
    // #1586: said once the tell is out. A replica may lag, so nothing is said from one.
    let mut note = None;
    // #1215: a READY opens a PR lifecycle, so it must name a PR (#1268), and not an issue.
    if TellKind::parse(&kind.trim().to_ascii_uppercase()) == TellKind::Ready {
        let repo = state::find_spawn(&state, &me.id).map(|sp| sp.request.repo.as_str());
        let named = state
            .pr_in(reference, &said)
            .filter(|(slug, _)| !repo.is_some_and(|own| state::names_a_task(slug, own)));
        // With no forge there is no pull request to name: say what to tell instead.
        if let Some(of) = named.as_ref().map(|(slug, _)| slug.as_str()).or(repo) {
            crate::forge::require_pulls(of)?;
        }
        let Some((slug, n)) = named else {
            anyhow::bail!("{}", ready_unmatched(reference, repo));
        };
        let gh = crate::forge::program();
        match crate::forge::not_a_pr(&gh, &slug, n).await {
            Some(crate::forge::NotAPr::Number) if crate::forge::remote_of(&slug).is_some() => {
                anyhow::bail!(
                    "READY refused: the server shows no pull request {slug}#pr{n}: there is none, or the token the settings name may not read that project's code"
                )
            }
            Some(crate::forge::NotAPr::Number) => {
                anyhow::bail!("READY refused: {slug}#{n} is not a pull request; name the PR")
            }
            Some(crate::forge::NotAPr::Repository) => anyhow::bail!(
                "READY refused: GitHub shows `gh` here no repository {slug}, so no review would start; name the PR as `<owner/repo>#{n}`"
            ),
            None => {}
        }
        let head = match crate::merge::live_head(&gh, &slug, n).await {
            Ok(head) => Some(head),
            // Nothing else there tells a head from one a force push threw away.
            Err(why) if crate::forge::remote_of(&slug).is_some() => {
                anyhow::bail!("READY refused: the head of {slug}#pr{n} cannot be read: {why}")
            }
            Err(_) => None,
        };
        said = ready_text(&slug, n, &said, head.as_deref()).map_err(anyhow::Error::msg)?;
        // #2252: a lead that tells a worker's READY before the worker did becomes the author.
        if replica.is_none()
            && let Some(owner) = owner_of_ready(ctx, &state, &slug, n, &me.id, &said).await
        {
            anyhow::bail!(
                "READY refused: the head stands in {}'s tree: the READY is theirs to send; pass it on as INFO",
                short(&owner)
            );
        }
        if replica.is_none() {
            note = state.ready_note(&slug, n, &me.id, chrono::Utc::now());
        }
    }
    // The replica never sees the acks `read` spooled, so it cannot gate: let it through.
    let gated = if replica.is_some() {
        eprintln!("agent-fleet: unread tells not checked (hub unreachable)");
        Ok(said.clone())
    } else {
        report_text(
            &state,
            &me.id,
            kind,
            said.clone(),
            *force,
            chrono::Utc::now(),
        )
    };
    let text = match gated {
        Ok(t) => t,
        Err(unread) => {
            eprintln!("{unread}");
            eprintln!(
                "agent-fleet: {kind} refused, you have unread tells above; act on them, run `agent-fleet read`, then tell again (emergency: `agent-fleet tell --force <agent> {kind} <ref> <text>`, flag before the text)"
            );
            std::process::exit(1);
        }
    };
    if text != said {
        eprintln!("agent-fleet: sent past unread tells (--force)");
    }
    // #456: an ASK or BLOCKED tell to the root or a lead also raises the ask or blocker on
    // its task, before the tell goes out: a failed raise sends nothing, so a retry is safe,
    // and the ask's id goes in the tell for its addressee to answer or pass on.
    let tell_kind = TellKind::parse(&kind.trim().to_ascii_uppercase());
    let mut text = text;
    if matches!(tell_kind, TellKind::Ask | TellKind::Blocked) {
        let ask = tell_kind == TellKind::Ask;
        let raised = match state.tell_raise(&me.id, &to, ask, &ctx.task_id(reference), &said) {
            state::TellRaise::NotRaised => None,
            state::TellRaise::NoTask => {
                eprintln!(
                    "agent-fleet: {kind} raised nothing: you own no single open task and `{reference}` names none of yours; `agent-fleet ask` or `block` raises it on one"
                );
                None
            }
            state::TellRaise::Reuse { task, id } => {
                println!("already open on {task}: {id}; none raised");
                Some(id)
            }
            state::TellRaise::Raise { task } => {
                let context = Some(format!(
                    "{} tell to {} on {reference}",
                    if ask { "ASK" } else { "BLOCKED" },
                    short(&to)
                ));
                let event = if ask {
                    let (lead, reference, _) = state.ask_names(&me.id, &task, None, None);
                    Known::AskRaised(AskRaised {
                        goal_yes: None,
                        addressee: Some(to.clone()),
                        passes: vec![],
                        merge_yes: None,
                        builds: None,
                        note_options: vec![],
                        not_urgent: false,
                        rule: None,
                        why: None,
                        lead,
                        reference,
                        question: said.clone(),
                        options: Vec::new(),
                        recommendation: None,
                        context,
                        cause: None,
                    })
                } else {
                    Known::BlockerRaised(BlockerRaised {
                        agent: None,
                        what: said.clone(),
                        owner: Some(to.clone()),
                        unblocks_when: None,
                        wake_at: None,
                        pid: None,
                        started: None,
                    })
                };
                let raised = ctx.task_event(&task, event).await.map_err(|e| {
                    e.context(format!(
                        "{kind} not sent: raising it on {task} failed; tell again"
                    ))
                })?;
                let close = if ask {
                    format!("agent-fleet ask withdraw {raised} --reason <why>")
                } else {
                    format!("agent-fleet unblock {raised}")
                };
                println!("raised on {task}; `{close}` once it clears");
                Some(raised)
            }
        };
        if let Some(id) = raised.filter(|_| ask) {
            text = format!("{text} {}", state::how_to_answer(&id));
        }
    }
    let text = if rerouted {
        format!("{text} {}", state::REROUTED)
    } else {
        text
    };
    // #2967: from the hub's own state only; a replica may lag.
    let owed = (replica.is_none())
        .then(|| state.owed_hint(&me.id, &to, kind, reference, chrono::Utc::now()))
        .flatten();
    let body = MsgSent {
        to: to.clone(),
        kind: kind.clone(),
        reference: reference.clone(),
        text,
        closes: Vec::new(),
        group: None,
        answer_by: None,
    };
    ctx.write(Envelope::new(me, &ctx.cli.project, Known::MsgSent(body)))
        .await?;
    for note in note.into_iter().chain(owed) {
        eprintln!("agent-fleet: {note}");
    }
    if chat_asks {
        println!(
            "queued: {} waits for the person's answer or yes in its chat in T3 Code; sent into the chat once that is at rest ({waiting} pending)",
            short(agent)
        );
    } else if busy {
        let how = if recipient_chat {
            "sent into its chat once that is at rest"
        } else if recipient_queues {
            "queued, read at its next tool call (`hook unread`) or turn boundary"
        } else {
            "delivers at its next tool call (`hook mail`) or when idle"
        };
        println!("queued: {} busy, {how} ({waiting} pending)", short(agent));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ready_of_the_pr_form_names_its_pull_request() {
        let mut s = State::default();
        let named = Some(("team/app".to_string(), 2));
        assert_eq!(s.pr_in("team/app#pr2", ""), named);
        assert_eq!(s.pr_in("team/app#2", ""), named);
        s.numbers_apart.insert("team/app".into());
        assert_eq!(s.pr_in("Team/App#pr2", ""), Some(("Team/App".into(), 2)));
        // There `#2` is the issue: a READY that names it starts no review.
        assert_eq!(s.pr_in("team/app#2", "READY team/app#2"), None);
    }

    /// #1268: a READY whose reference lacks the owner started no review and nobody was told. Its
    /// refusal gives the right form, filled in only as far as the reference and the sender's own
    /// repository prove it.
    #[test]
    fn a_ready_that_names_no_pr_is_refused_with_the_right_form() {
        let own = Some("o/repo");
        for (reference, repo, form) in [
            ("repo#4985", own, "`o/repo#4985`"),
            ("Repo#4985", own, "`o/repo#4985`"),
            ("#4985", own, "`o/repo#4985`"),
            ("other#4985", own, "`<owner/repo>#4985`"),
            ("repo/1541#4985", own, "`o/repo#4985`"),
            ("other/1541#4985", own, "`<owner/repo>#4985`"),
            ("repo#4985", None, "`<owner/repo>#4985`"),
            ("task:repo/x", own, "`<owner/repo>#<pr>`"),
        ] {
            // A task in place of the repository has the form of one (#1611).
            let read = state::pr_of(reference, "ready at the head");
            assert_eq!(read.is_some(), reference.contains("/1541"), "{read:?}");
            let why = ready_unmatched(reference, repo);
            assert!(why.contains(&format!("use {form} as")), "{why}");
        }
        // One named in full, in the reference or in the text, still goes out.
        assert!(state::pr_of("o/repo#4985", "").is_some());
        assert!(state::pr_of("task:repo/x", "PR o/repo#4985").is_some());
    }

    /// #1268, #1316: a READY goes out only when its review starts at the PR's head. The test asks
    /// the fold itself where the review starts, so the two cannot drift apart.
    #[test]
    fn a_ready_starts_its_review_at_the_prs_head_or_is_refused() {
        use crate::pr_lifecycle::ReviewState;
        let head = "0123456789abcdef0123456789abcdef01234567";
        let foreign = "fedcba9876543210fedcba9876543210fedcba98";
        let starts_at = |text: &str| {
            let mut s = State::default();
            s.apply(
                &Envelope::new(
                    Actor {
                        kind: ActorKind::Agent,
                        id: "agent:h/s/dv".into(),
                    },
                    "p",
                    Known::MsgSent(MsgSent {
                        to: "agent:h/s/lead".into(),
                        kind: "READY".into(),
                        reference: "o/r#7".into(),
                        text: text.into(),
                        closes: Vec::new(),
                        group: None,
                        answer_by: None,
                    }),
                )
                .into_event(),
            );
            s.open_pr("o/r", 7).and_then(|o| match &o.review {
                ReviewState::Due { sha, .. } => Some(sha.clone()),
                _ => None,
            })
        };
        for said in [
            format!("done. Head: {head}"),
            format!("`{}`, tests green", head.to_uppercase()),
            format!("done at {}", &head[..8]),
            format!("at {head}, after x/y merged {foreign}"),
        ] {
            let text = ready_text("o/r", 7, &said, Some(head)).expect(&said);
            assert!(text.starts_with(&said), "{text}");
            assert_eq!(starts_at(&text).as_deref(), Some(head), "{said}");
        }
        for said in [
            "done, tests green".to_string(),
            format!("done at {foreign}"),
            format!("done at {}", &foreign[..8]),
        ] {
            let why = ready_text("o/r", 7, &said, Some(head)).expect_err(&said);
            assert!(why.contains(&format!("now is {head}")), "{why}");
        }
        // GitHub did not answer: the text must start a review by itself.
        for (said, ok) in [
            (format!("done at {foreign}"), true),
            (format!("done at {}", &head[..8]), false),
        ] {
            assert_eq!(starts_at(&said).is_some(), ok, "{said}");
            assert_eq!(ready_text("o/r", 7, &said, None).is_ok(), ok, "{said}");
        }
    }

    /// The principal's test for #126: a busy Claude agent gets a tell; at its next turn `agent-fleet read`
    /// acks it, so it is read and never rung again; one left unacked is due for a retransmit.
    #[test]
    fn a_tell_read_at_the_next_turn_is_acked_and_an_unacked_one_comes_due() {
        let now = chrono::Utc::now();
        let ev = |id: &str, actor: Actor, re: Option<&str>, mins: i64, body| {
            let mut e = Envelope::new(actor, "p", body);
            e.id = id.into();
            e.re = re.map(str::to_string);
            let mut e = e.into_event();
            e.ts = now - chrono::Duration::minutes(mins);
            e
        };
        let agent = |id: &str| Actor {
            kind: ActorKind::Agent,
            id: id.into(),
        };
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let b = "agent:h/s/b";
        let tell = |id: &str, mins| {
            ev(
                id,
                agent("agent:h/s/a"),
                None,
                mins,
                Known::MsgSent(MsgSent {
                    to: b.into(),
                    kind: "ASK".into(),
                    reference: "r".into(),
                    text: id.into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            )
        };
        // Queued into b's busy pane: delivered, with an ack asked for.
        let delivered = |id: &str, re: &str, mins| {
            ev(
                id,
                host.clone(),
                Some(re),
                mins,
                Known::MsgDelivered(MsgDelivered {
                    to: b.into(),
                    observed: AgentState::Working,
                    rung: None,
                    attempts: Some(1),
                    ack: true,
                    session: None,
                    taken: false,
                }),
            )
        };
        let mut s = State::fold(&[tell("t1", 20), delivered("d1", "t1", 19)]);
        let acks = read_acks(&s, &agent(b), "p", now);
        assert_eq!(acks.len(), 1);
        assert_eq!(acks[0].re.as_deref(), Some("t1"));
        assert_eq!(acks[0].actor.id, b);
        for a in acks {
            s.apply(&a.into_event());
        }
        assert!(s.unread().is_empty() && s.mail["t1"].ended().is_some());
        assert!(read_acks(&s, &agent(b), "p", now).is_empty(), "read once");
        // Never read: due for a retransmit once its backoff is up.
        s.apply(&tell("t2", 10));
        s.apply(&delivered("d2", "t2", 6));
        let u = &s.unread()["t2"];
        assert!(now - u.delivered >= host::retransmit_after(u.rings));
        // Another agent's read acks nothing of b's.
        assert!(read_acks(&s, &agent("agent:h/s/c"), "p", now).is_empty());
    }

    #[test]
    fn read_again_shows_the_last_30_and_never_one_read_in_part() {
        let t0 = Utc::now();
        let at = |m: i64| t0 + chrono::Duration::minutes(m);
        let agent = |id: &str| Actor {
            kind: ActorKind::Agent,
            id: id.into(),
        };
        let mut s = State::default();
        let tell = |s: &mut State, n: usize, read: Option<i64>| {
            let id = format!("t{n:02}");
            let from = agent("agent:h/s/lead");
            let sent = Known::MsgSent(MsgSent {
                to: "agent:h/s/b".into(),
                kind: "GO".into(),
                reference: format!("o/r#{n}"),
                text: "go".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            let mut e = Envelope::new(from, "p", sent);
            e.id = id.clone();
            s.apply(&e.into_event());
            if let Some(m) = read {
                let mut ack = read_ack(&agent("agent:h/s/b"), "p", &id);
                ack.ts = at(m);
                s.apply(&ack.into_event());
            }
        };
        let ids = |s: &State, spooled: &[(String, chrono::DateTime<Utc>)]| -> Vec<String> {
            let read = read_tells(s, "agent:h/s/b", spooled);
            read.iter().map(|(id, _)| (*id).clone()).collect()
        };
        for n in 0..40 {
            tell(&mut s, n, Some(n as i64));
        }
        assert_eq!(ids(&s, &[])[..2], ["t10", "t11"]);
        assert_eq!(ids(&s, &[]).len(), 30);
        // One read of 34, then one tell read by the hook: the 34 are all still shown.
        for n in 40..74 {
            tell(&mut s, n, Some(100));
        }
        assert_eq!(ids(&s, &[]).len(), 34);
        tell(&mut s, 74, Some(101));
        assert_eq!(ids(&s, &[]).len(), 35);
        // Unread to the state, read by a `msg.read` still in the spool.
        tell(&mut s, 75, None);
        let spooled = [("t75".to_string(), at(102))];
        assert_eq!(ids(&s, &spooled).last().unwrap(), "t75");
        assert!(read_tells(&s, "agent:h/s/c", &[]).is_empty());
    }

    #[test]
    fn the_marked_line_names_every_tell_and_how_to_see_it_again() {
        assert_eq!(marked_line(&[]), None);
        assert_eq!(
            marked_line(&["lead GO o/r#1".into()]).unwrap(),
            "marked read: 1 tell: lead GO o/r#1. See it again: agent-fleet read --again"
        );
        let thirty: Vec<String> = (0..30).map(|n| format!("lead GO o/r#{n}")).collect();
        let line = marked_line(&thirty).unwrap();
        assert!(
            line.starts_with("marked read: 30 tells: lead GO o/r#0, "),
            "{line}"
        );
        assert!(
            line.ends_with("lead GO o/r#29. See them again: agent-fleet read --again"),
            "{line}"
        );
        assert!(!line.contains('\n'));
    }

    #[test]
    fn tell_refuses_a_dead_agent_and_an_unheld_coordinator_role() {
        let mut s = State::default();
        let up = |s: &mut State, id: &str| {
            s.agents.insert(
                id.into(),
                state::Agent {
                    bg_job: false,
                    life: String::new(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state: AgentState::Idle,
                    since: Utc::now(),
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: None,
                },
            );
        };
        let err = |r: Result<String>| r.unwrap_err().to_string();
        assert!(err(tell_to(&s, "agent:h/s/w9:p1")).contains("is not up"));
        assert!(err(tell_to(&s, "w9:p1")).contains("no agent named"));
        assert!(err(tell_to(&s, COORDINATOR)).contains("nobody holds the coordinator role"));
        // A chat that asks before it has taken the role: the sender reads that (#2227).
        up(&mut s, "agent:h/s/seat");
        let seat = s.agents.get_mut("agent:h/s/seat").unwrap();
        seat.pane = Some(crate::mux::SEAT_PANE.into());
        assert!(err(tell_to(&s, COORDINATOR)).contains("nobody holds"));
        let seat = s.agents.get_mut("agent:h/s/seat").unwrap();
        seat.state = AgentState::Blocked;
        assert!(err(tell_to(&s, COORDINATOR)).contains("waits for the person's yes"));
        s.agents.remove("agent:h/s/seat");
        up(&mut s, "agent:h/s/w1:p1");
        assert_eq!(tell_to(&s, "agent:h/s/w1:p1").unwrap(), "agent:h/s/w1:p1");
        assert_eq!(tell_to(&s, "w1:p1").unwrap(), "agent:h/s/w1:p1");
        s.roles.insert(
            "agent:h/s/w1:p1".into(),
            state::Role {
                level: Level::RootCoordinator,
                lead: None,
                domain: None,
                by: "agent:h/s/w1:p1".into(),
                since: Utc::now(),
            },
        );
        // The role name stays in the message, so delivery follows the role to its holder.
        assert_eq!(tell_to(&s, COORDINATOR).unwrap(), COORDINATOR);
    }

    #[test]
    fn a_tell_to_a_name_a_rename_replaced_goes_to_the_agent_under_its_new_name() {
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/new-1".into(),
            state::Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: Some("w1:p1".into()),
                state: AgentState::Idle,
                since: Utc::now(),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        s.renamed
            .insert("agent:h/s/old-1".into(), "agent:h/s/new-1".into());
        for old in ["old-1", "agent:h/s/old-1", "new-1"] {
            assert_eq!(tell_to(&s, old).unwrap(), "agent:h/s/new-1", "{old}");
        }
    }

    #[test]
    fn a_report_with_unread_tells_is_refused_unless_forced() {
        let mut s = State::default();
        let me = "agent:h/s/dv-1";
        let now = Utc::now();
        let send =
            |s: &State, kind: &str, force| report_text(s, me, kind, "shipped".into(), force, now);
        let mut reports: Vec<&str> = TellKind::NAMED
            .iter()
            .filter(|(k, _)| k.is_report())
            .map(|(_, name)| *name)
            .collect();
        reports.sort_unstable();
        assert_eq!(reports, ["DONE", "MERGED", "READY", "REPORT"]);
        // The lead is an agent of this hub.
        s.roles.insert(
            "agent:h/s/lead".into(),
            state::Role {
                level: event::Level::DomainLead,
                lead: None,
                domain: None,
                by: me.into(),
                since: now,
            },
        );
        // Clean path: no unread tells.
        for &k in &reports {
            assert_eq!(send(&s, k, false).unwrap(), "shipped");
        }
        s.mail.insert(
            "01A".into(),
            crate::tell::Mail::sent(state::Msg {
                from: "agent:h/s/lead".into(),
                to: me.into(),
                kind: "ASK".into(),
                reference: "o/r#1".into(),
                text: "rebase first".into(),
                since: Utc::now(),
            }),
        );
        for &k in &reports {
            let err = send(&s, k, false).unwrap_err();
            assert!(
                err.contains("rebase first"),
                "{k} lists the unread tell: {err}"
            );
        }
        assert!(
            send(&s, "done", false).is_err(),
            "kind case does not matter"
        );
        assert_eq!(
            send(&s, "OPEN", false).unwrap(),
            "shipped",
            "other kinds pass"
        );
        assert_eq!(
            send(&s, "DONE", true).unwrap(),
            "shipped [forced past 1 unread tell: ASK o/r#1 from lead]"
        );
    }

    /// #2352: a lead's `tell ASK` to another lead or to the coordinator names its addressee and
    /// raises no operator card; `agent-fleet ask` to the operator still reaches the board.
    #[tokio::test]
    async fn a_leads_ask_tell_names_its_addressee_while_ask_reaches_the_board() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = hub::router(
            hub::Hub::new(Store::open(&data.join("hub.db")).unwrap()).unwrap(),
            "tok".into(),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();

        let (root, lead_a, lead_b) = ("agent:h/s/root", "agent:h/s/lead-a", "agent:h/s/lead-b");
        let seed = Client::new(&base, "tok".into(), data.join("spool.jsonl"));
        let by = |id: &str, body: Known| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: id.into(),
                },
                "r",
                body,
            )
            .task("task:r/7")
        };
        let host_up = |agent: &str| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "r",
                Known::AgentUp(AgentUp {
                    agent: agent.into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: None,
                }),
            )
        };
        let role = |agent: &str, level, lead: Option<&str>| {
            Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: lead.map(str::to_string),
                domain: None,
            })
        };
        for e in [
            host_up(root),
            host_up(lead_a),
            host_up(lead_b),
            by(root, role(root, Level::RootCoordinator, None)),
            by(root, role(lead_a, Level::DomainLead, Some(root))),
            by(root, role(lead_b, Level::DomainLead, Some(root))),
            by(
                root,
                Known::TaskCreated(TaskCreated {
                    title: "t".into(),
                    url: Some("https://github.com/o/r/issues/7".into()),
                }),
            ),
            by(
                root,
                Known::TaskAssigned(TaskAssigned {
                    agent: lead_a.into(),
                    lead: Some(root.into()),
                    expect: None,
                }),
            ),
        ] {
            seed.write_exclusive(&e).await.unwrap();
        }

        let ctx_of = |extra: &[&str]| {
            let mut args = vec![
                "agent-fleet",
                "--hub",
                &base,
                "--token-file",
                token.to_str().unwrap(),
                "--as",
                lead_a,
                "--project",
                "r",
            ];
            args.extend(extra);
            Ctx {
                cli: Cli::try_parse_from(args).unwrap(),
                paths: Paths { dir: data.clone() },
            }
        };

        // Lead -> another lead: addressed to that lead, no operator card.
        tell(&ctx_of(&["tell", lead_b, "ASK", "task:r/7", "yours?"]))
            .await
            .unwrap();
        let state = State::fold(&seed.all_events().await.unwrap());
        assert!(
            state.inbox().is_empty(),
            "a lead's ASK to another lead raises no operator card"
        );

        // Lead -> coordinator: addressed to the coordinator, no operator card while root is up.
        tell(&ctx_of(&[
            "tell",
            COORDINATOR,
            "ASK",
            "task:r/7",
            "ship now?",
        ]))
        .await
        .unwrap();
        let events = seed.all_events().await.unwrap();
        let state = State::fold(&events);
        assert!(
            state.inbox().is_empty(),
            "a lead's ASK to the coordinator raises no operator card while root is up"
        );

        // Lead -> operator via `agent-fleet ask`: reaches the board.
        crate::cli::tasks::ask(
            &ctx_of(&[
                "ask",
                "task:r/7",
                "approve spend?",
                "--rule",
                "money",
                "--why",
                "It costs money.",
            ]),
            Utc::now(),
        )
        .await
        .unwrap();
        let events = seed.all_events().await.unwrap();
        let state = State::fold(&events);
        let addressed: Vec<_> = events
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::AskRaised(d)) => Some(d.addressee.as_deref()),
                _ => None,
            })
            .collect();
        assert_eq!(addressed, [Some(lead_b), Some(COORDINATOR), None]);
        let inbox = state.inbox();
        assert_eq!(
            inbox.len(),
            1,
            "only the ask to the operator reaches the board"
        );
        assert_eq!(inbox[0].ask.question, "approve spend?");
        let sent_asks: Vec<_> = events
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == "ASK" => Some(m),
                _ => None,
            })
            .collect();
        assert_eq!(sent_asks.len(), 2);
        assert!(
            sent_asks
                .iter()
                .all(|m| m.text.contains("agent-fleet ask answer")),
            "lead ASK tells carry the answer/pass note: {sent_asks:?}"
        );
        server.abort();
    }
}

#[cfg(test)]
mod another_hub {
    use super::*;

    const ME: &str = "agent:h/s/lead";
    const HERE: &str = "agent:h/s/coordinator";
    const THERE: &str = "agent:other/s/coordinator";

    fn state() -> State {
        let mut s = State::default();
        for (id, level) in [(ME, Level::DomainLead), (HERE, Level::RootCoordinator)] {
            let up = Known::AgentUp(event::AgentUp {
                agent: id.into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: None,
            });
            let role = Known::AgentRole(event::AgentRole {
                agent: id.into(),
                level: Some(level),
                lead: None,
                domain: None,
            });
            for body in [up, role] {
                let host = Actor {
                    kind: event::ActorKind::Host,
                    id: "host:h".into(),
                };
                s.apply(&Envelope::new(host, "p", body).into_event());
            }
        }
        let tell = Known::MsgSent(MsgSent {
            to: ME.into(),
            kind: "ASK".into(),
            reference: "o/r#7".into(),
            text: "?".into(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        let there = Actor {
            kind: event::ActorKind::Agent,
            id: THERE.into(),
        };
        s.apply(&Envelope::new(there, "p", tell).into_event());
        s
    }

    #[test]
    fn a_sender_of_another_hub_is_named_in_full_and_no_reply_goes_astray() {
        let (s, now) = (state(), chrono::Utc::now());
        let (id, m) = s.unread_for(ME, now)[0];
        let from = s.sender(&m.from, now);
        assert_eq!(from, format!("{THERE} (of another hub)"));
        let line = crate::tell::mail_line(id, &from, m);
        assert!(line.contains(&format!("[fleet {from}→lead] ASK")), "{line}");
        assert_eq!(
            crate::tell::doorbell_id(&line[line.find('[').unwrap()..]),
            Some(id.as_str())
        );
        let bell = crate::host::doorbell(&from, &m.to, &m.kind, &m.reference, &m.text, id, false);
        assert!(bell.starts_with(&format!("[fleet {from}→lead]")), "{bell}");
        assert_eq!(s.sender(HERE, now), "coordinator");
        assert_eq!(s.sender("agent:h/chat/1a2b", now), "1a2b", "a hand-in chat");

        let refused = tell_to(&s, THERE).unwrap_err().to_string();
        assert!(
            refused.contains("another hub") && refused.contains("o/r#7"),
            "{refused}"
        );
        let to = tell_to(&s, "coordinator").unwrap();
        assert_eq!(s.recipient(&to), Some(HERE), "the short name is this hub's");
        let said = other_of_the_name(&s, ME, "coordinator", &to, now).unwrap();
        assert!(said.contains(HERE) && said.contains(THERE), "{said}");
        assert_eq!(other_of_the_name(&s, HERE, "coordinator", &to, now), None);
        assert_eq!(other_of_the_name(&s, ME, "lead", ME, now), None);
    }

    /// #2884: a spooled answer is not on the board, and the line says so.
    #[test]
    fn a_queued_board_answer_is_not_said_to_be_on_the_board() {
        assert_eq!(
            board_said("press:p", false),
            "answered press:p on the board"
        );
        assert!(board_said("press:p", true).starts_with("queued: press:p is not answered"));
    }
}
