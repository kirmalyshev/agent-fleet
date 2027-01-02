//! A chat outside the fleet, as in T3 Code, hands work in and hears of it (#2192): `hand-in`
//! writes a `TASK` as `agent:<host>/chat/<id>`, `follow` waits for its questions and its report.
//! The chat is never up and nothing is mailed to it: it reads the hub.

use crate::event::{ActorKind, BOARD_ACTOR};
use crate::fleet_config::Profile;
use crate::program::screen::{CLAUDE_TRUST_CAUSE, CLAUDE_WOULD_ASK};
use crate::state::AskState;
use crate::state::{
    ANSWERS, BOARD_TASK, CHAT_REF, GivenPhase, GivenWork, chat_task_head, chat_task_text,
};
use crate::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// In `--seen` beside the questions' ids: the missing trust was said (#3344).
const SEEN_TRUST: &str = "trust";
/// In `--seen`: it was said at a wait's limit that no agent has started.
const SEEN_UNSTARTED: &str = "unstarted";

/// How long `follow` waits for news before it ends: within the 2 hours a chat lets it run.
const WAIT: Duration = Duration::from_secs(110 * 60);
/// The longest wait on the hub's events before the state is read anyway, and the shortest.
const LOOK: Duration = Duration::from_secs(10 * 60);
const RETRY: Duration = Duration::from_secs(5);

/// How long the hub of each fleet gets to say what it serves.
const ASK_LIMIT: Duration = Duration::from_secs(10);

/// What the hub of a fleet says of a repository.
#[derive(Clone, Copy, PartialEq)]
enum Serves {
    Yes,
    No,
    /// It did not answer, or there is no token to ask it with.
    Silent,
}

/// The fleet to hand `repo` in to when `--instance` does not say: the one whose fleet.toml lists
/// it, else the one whose hub has a host that serves it (a host knows repositories in other
/// ways too). None: the default stands. A hub named on the command is asked by `hand-in` itself.
pub(crate) async fn instance_for(repo: &str, hub_named: bool) -> Result<Option<String>> {
    let listed = |name: &str| {
        crate::fleet_config::machine_dir(name)
            .and_then(|d| crate::fleet_config::registered(&d).ok())
            .is_some_and(|repos| repos.keys().any(|r| r.eq_ignore_ascii_case(repo)))
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    instance_in(&Paths::base()?, repo, hub_named, listed, &args).await
}

/// [`instance_for`] with the data dir, what each fleet.toml lists and the command given.
async fn instance_in(
    base: &std::path::Path,
    repo: &str,
    hub_named: bool,
    listed: impl Fn(&str) -> bool,
    args: &[String],
) -> Result<Option<String>> {
    let all = Paths::instance_dirs_in(base).context("the instances cannot be listed")?;
    if all.len() < 2 {
        return Ok(None);
    }
    let has: Vec<&str> = all
        .iter()
        .map(|(name, _)| name.as_str())
        .filter(|name| listed(name))
        .collect();
    match has.as_slice() {
        [one] => return Ok(Some(one.to_string())),
        [] if hub_named => return Ok(None),
        [] => {}
        many => bail!(
            "which fleet? {repo} is in {}. Run one of:\n{}",
            many.join(", "),
            with_instance(many, args)
        ),
    }
    // The default always stands in the list, also where only named fleets were ever set up.
    let fleets: Vec<&(String, String)> = all
        .iter()
        .filter(|(_, dir)| !crate::worktree::no_fleet_files(&[dir.into()]))
        // One with no hub yet serves nothing, and cannot be handed anything.
        .filter(|(name, dir)| Paths { dir: dir.into() }.hub_url(name).is_some())
        .collect();
    if fleets.is_empty() {
        return Ok(None);
    }
    let asked = fleets.iter().map(|(name, dir)| serves(name, dir, repo));
    let said = futures_util::future::join_all(asked).await;
    let those = |what: Serves| -> Vec<&str> {
        let of = fleets.iter().zip(&said).filter(|(_, s)| **s == what);
        of.map(|((name, _), _)| name.as_str()).collect()
    };
    let (yes, silent) = (those(Serves::Yes), those(Serves::Silent));
    let passed = match silent.is_empty() {
        true => String::new(),
        false => format!("no answer from the hub of {}", silent.join(", ")),
    };
    if let [one] = yes.as_slice() {
        if !passed.is_empty() {
            eprintln!("agent-fleet: {passed}; passed over");
        }
        return Ok(Some(one.to_string()));
    }
    let names: Vec<&str> = fleets.iter().map(|(name, _)| name.as_str()).collect();
    let (why, choose) = match yes.is_empty() {
        true => (
            format!("no fleet of this computer says it serves {repo}"),
            names,
        ),
        false => (format!("{repo} is served by {}", yes.join(", ")), yes),
    };
    let passed = match passed.is_empty() {
        true => passed,
        false => format!(" ({passed})"),
    };
    bail!(
        "which fleet? {why}{passed}. Run one of:\n{}",
        with_instance(&choose, args)
    )
}

async fn serves(name: &str, dir: &str, repo: &str) -> Serves {
    let asked = async {
        let paths = Paths { dir: dir.into() };
        let token = client::read_token(&paths.token())?;
        let hub = paths.hub_url(name).context("no hub yet")?;
        let hub = Client::new(&hub, token, paths.spool());
        hub.state_within(ASK_LIMIT).await
    };
    match asked.await {
        Ok(state) => {
            let has = |h: &state::Host| h.repos.iter().any(|r| r.eq_ignore_ascii_case(repo));
            match state.hosts.values().any(has) {
                true => Serves::Yes,
                false => Serves::No,
            }
        }
        Err(_) => Serves::Silent,
    }
}

/// The command as it was typed, once for each of `fleets`; its standard input is not in it.
fn with_instance(fleets: &[&str], args: &[String]) -> String {
    let rest: Vec<String> = args.iter().map(|a| crate::cmdline::sh_quote(a)).collect();
    let line = |f: &&str| format!("  agent-fleet --instance {f} {}", rest.join(" "));
    fleets.iter().map(line).collect::<Vec<_>>().join("\n")
}

/// The chat's own id: the thread's, where the program says it.
fn chat_id(var: impl Fn(&str) -> Option<String>) -> String {
    let in_pane = crate::seat::PANE_MARKS.iter().any(|k| var(k).is_some());
    let thread = ["T3CODE_THREAD_ID", "CODEX_THREAD_ID"]
        .iter()
        .find_map(|k| var(k))
        .filter(|_| !in_pane);
    let id: String = thread
        .unwrap_or_else(|| ulid::Ulid::new().to_string())
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    // The end: the start of a thread id is its time, which chats of one minute share.
    id[id.len().saturating_sub(12)..].to_ascii_lowercase()
}

/// `words`, or for `-` the standard input, so that no quote or `$` of the person's words passes
/// through a shell. The last line break of a here-document is not theirs.
pub(crate) fn words_or_stdin(words: String) -> Result<String> {
    read_words(words, std::io::stdin().lock())
}

fn read_words(words: String, mut input: impl std::io::Read) -> Result<String> {
    if words != "-" {
        return Ok(words);
    }
    let mut read = String::new();
    input
        .read_to_string(&mut read)
        .context("read the words from the standard input")?;
    if read.ends_with('\n') {
        read.pop();
    }
    Ok(read)
}

/// The command `line` reading the person's words from its standard input. The mark that ends
/// them is new each time: a line of the words that is the mark would end them early, and the
/// shell would run what follows.
fn with_words(line: &str, whose: &str) -> String {
    let new = ulid::Ulid::new().to_string();
    let mark = format!("WORDS_{}", &new[new.len() - 10..]);
    format!("{line} - <<'{mark}'\n<{whose} words>\n{mark}")
}

/// An agent's words, each line marked, so that none passes for a command printed for the chat:
/// those alone stand without the mark. [`ui::visible`] texts only: it leaves no other line break.
fn marked(words: &str) -> String {
    let words = words.strip_suffix('\n').unwrap_or(words);
    words.split('\n').map(|l| format!("> {l}\n")).collect()
}

/// The command that tells the coordinator the person no longer wants `task`.
fn call_off_line(flag: &str, chat: &str, task: &str) -> String {
    let line = format!("agent-fleet{flag} --as {chat} tell coordinator {CALL_OFF} {task}");
    format!(
        "the person no longer wants it (use the end mark exactly as printed): {}",
        with_words(&line, "their")
    )
}

/// The tell's kind for that: it rings, and is neither `STOP` (the merge brake) nor informational.
const CALL_OFF: &str = "CHANGES";

/// Why a chat's `CHANGES` about `task` is refused: it is over already, and here is its report.
pub(crate) fn refuses_call_off(s: &State, kind: &str, task: &str) -> Option<String> {
    let work = s.given_work.get(task).filter(|w| w.chat.is_some())?;
    match &work.phase {
        GivenPhase::Answered { words, .. } if kind == CALL_OFF => Some(format!(
            "{task} is over already, nothing to call off. Its report:\n{}",
            marked(&ui::visible(words))
        )),
        _ => None,
    }
}

/// ` --instance <name>` for the commands printed, where one is needed.
fn instance_flag(ctx: &Ctx) -> String {
    match ctx.cli.instance.as_str() {
        client::DEFAULT_INSTANCE => String::new(),
        name => format!(" --instance {name}"),
    }
}

pub(crate) async fn hand_in(ctx: &Ctx, now: DateTime<Utc>) -> Result<()> {
    let Cmd::HandIn { repo, note, words } = &ctx.cli.cmd else {
        unreachable!()
    };
    let words = words_or_stdin(words.join(" "))?;
    if words.trim().is_empty() {
        bail!("nothing to hand in: say what the person wants");
    }
    // Asked first: an older hub would take the task and then refuse its report.
    let schema = ctx.client()?.schema().await?;
    if schema["schemas"]["state"]["$defs"]["GivenWork"]["properties"]["chat"].is_null() {
        bail!(
            "nothing handed in: this hub is too old to bring a report back to a chat; update agent-fleet on the hub's machine and try again"
        );
    }
    let state = ctx.state_to_show().await?;
    let served = |h: &state::Host| h.repos.iter().any(|r| r.eq_ignore_ascii_case(repo));
    if !state.hosts.values().any(served) {
        bail!("nothing handed in: no host of this fleet has {repo} (`agent-fleet repo ls`)");
    }
    let Some(project) = state.coordinator().and_then(|c| c.split('/').nth(1)) else {
        bail!(
            "nothing handed in: no coordinator is up; `agent-fleet coordinator claude` starts one"
        );
    };
    // An agent of the fleet that hands in goes round its lead.
    if let Ok(me) = ctx.me().await
        && state.agents.contains_key(&me.id)
    {
        bail!(
            "nothing handed in: {} is an agent of this fleet; tell your lead instead (`agent-fleet tell`)",
            me.id
        );
    }
    let actor = chat_actor(ctx, &chat_id(crate::seat::var));
    let text = chat_task_text(repo, &words, note.as_deref());
    let task = give(ctx, actor.clone(), project, text, now).await?;
    let flag = instance_flag(ctx);
    let trust = untrusted(ctx, &state, repo, now).map(|u| u.lines(&flag));
    print!("{}", handed_in(&flag, &actor.id, &task, trust.as_deref()));
    Ok(())
}

/// The actor of the chat `id` on this machine.
pub(crate) fn chat_actor(ctx: &Ctx, id: &str) -> event::Actor {
    event::Actor {
        kind: ActorKind::Agent,
        id: format!("agent:{}/chat/{id}", ctx.host_name()),
    }
}

/// Writes the `TASK` by which the chat `actor` hands `text` to the coordinator; its event id.
pub(crate) async fn give(
    ctx: &Ctx,
    actor: event::Actor,
    project: &str,
    text: String,
    now: DateTime<Utc>,
) -> Result<String> {
    let id = actor.id.rsplit('/').next().unwrap_or_default().to_string();
    let mut e = Envelope::new(
        actor,
        project,
        Known::MsgSent(event::MsgSent {
            to: event::COORDINATOR.into(),
            kind: BOARD_TASK.into(),
            reference: format!("{CHAT_REF}{id}"),
            text,
            closes: Vec::new(),
            group: None,
            answer_by: None,
        }),
    );
    e.ts = now;
    // Never spooled: the person is told it is in only when it is.
    ctx.client()?.write_unspooled(&e).await?;
    Ok(e.id)
}

/// What `hand-in` prints; `trust`: the lines of a trust that is missing, said here once.
fn handed_in(flag: &str, chat: &str, task: &str, trust: Option<&str>) -> String {
    let seen: Vec<String> = trust.iter().map(|_| SEEN_TRUST.into()).collect();
    let wait = again(task, &seen, flag);
    format!(
        "handed to the fleet as task {task}\n\
         {}\
         how is it going: agent-fleet follow {task} --now{flag}\n\
         wait for news (in the background): {wait}\n\
         {}\n",
        trust.unwrap_or_default(),
        call_off_line(flag, chat, task)
    )
}

/// What `follow` has to say of a task.
#[derive(Debug, Default)]
struct News {
    text: String,
    /// The questions in `text`, by id.
    asked: Vec<String>,
    /// Nothing more will come: the report is in `text`, or nobody will take the task up.
    over: bool,
}

/// What waits on the person of the questions about `work`, but those in `seen`: asked by an agent
/// started for it or about one of its tasks, or a card that passes such a question on. One that
/// waits on a lead is the lead's to answer.
fn questions(s: &State, work: &GivenWork, seen: &[String], now: DateTime<Utc>, flag: &str) -> News {
    let tasks = |t: &str| work.agents.values().any(|l| l.tasks.contains(t));
    let is_of_work =
        |by: &str, task: Option<&str>| work.agents.contains_key(by) || task.is_some_and(tasks);
    let passes_one_on = |card: &str| {
        s.asks.values().any(|a| match a {
            AskState::Passed(p) => p.card == card && is_of_work(&p.ask.by, p.ask.task.as_deref()),
            _ => false,
        })
    };
    let mut news = News::default();
    for ask in s.asks.keys().filter(|id| !seen.contains(id)) {
        let Some(card) = ui::Card::of(s, ask, now) else {
            continue;
        };
        if card
            .waits_on_the_person()
            .is_some_and(|(by, task)| is_of_work(by, task) || passes_one_on(ask))
        {
            news.text += &marked(&card.text());
            news.text += &how_to_answer(s, work, ask, flag);
            news.asked.push(ask.clone());
        }
    }
    news
}

/// What the chat does with the question `ask`: pass the person's words on, or send them to the
/// board. The words go through the standard input, so the shell reads none of them.
fn how_to_answer(s: &State, work: &GivenWork, ask: &str, flag: &str) -> String {
    let Some(chat) = &work.chat else {
        return String::new();
    };
    // `x` stands for the words to come: what is asked here is whether the card takes any.
    if s.refuses_chat_answer(chat, ask, Some("x")).is_some() {
        return format!("needs the person's press on the board: `agent-fleet{flag} ui`\n\n");
    }
    let line = format!(
        "agent-fleet{flag} --as {chat} ask withdraw {ask} --reason \"answered in the chat\" --answer"
    );
    format!(
        "ask the person, wait for their answer, and pass on their words, with the end mark exactly as printed here. Add --from-now-on only where the person said it holds from now on, not for one case; in doubt leave it out.\n{}\n\n",
        with_words(&line, "the person's")
    )
}

/// The news of the chat task `id` since the questions in `seen` were shown. `logged` is the
/// report read from the log, for a task the state no longer follows.
fn news(
    s: &State,
    id: &str,
    seen: &[String],
    logged: Option<&str>,
    now: DateTime<Utc>,
    flag: &str,
) -> Result<News> {
    let work = s.given_work.get(id).filter(|w| w.chat.is_some());
    let report = logged.or_else(|| match &work?.phase {
        GivenPhase::Answered { words, .. } => Some(words),
        GivenPhase::Open => None,
    });
    if let Some(words) = report {
        let mut text = format!("Report on {id}:\n{}", marked(&ui::visible(words)));
        let open = work
            .map(|w| questions(s, w, &[], now, flag))
            .unwrap_or_default();
        if !open.asked.is_empty() {
            text += &format!("\nStill open:\n{}", open.text);
        }
        return Ok(News {
            text,
            asked: open.asked,
            over: true,
        });
    }
    let Some(work) = work else {
        bail!(
            "no task {} from a chat: the id is unknown, or it was closed too long ago to be kept",
            ui::visible(id)
        );
    };
    if s.mail
        .get(id)
        .is_some_and(|m| matches!(m.state(), crate::tell::MailState::DeadLettered { .. }))
    {
        return Ok(News {
            text: "The coordinator never read this task. Hand it in again.\n".into(),
            over: true,
            ..News::default()
        });
    }
    Ok(questions(s, work, seen, now, flag))
}

/// The present state in a line, for `--now`.
fn standing(s: &State, id: &str) -> Option<String> {
    let work = s.given_work.get(id)?;
    if !matches!(work.phase, GivenPhase::Open) {
        return None;
    }
    let read = !s.mail.get(id).is_some_and(|m| {
        matches!(
            m.state(),
            crate::tell::MailState::Sent | crate::tell::MailState::Delivered { .. }
        )
    });
    let agents: Vec<&str> = work.agents.keys().map(|a| short(a)).collect();
    Some(match (s.outcome_of(work), read) {
        (_, false) if agents.is_empty() => "The coordinator has not read it yet.".into(),
        (state::Outcome::Unlinked, _) => "The coordinator has it; no agent is started yet.".into(),
        (state::Outcome::Done, _) => "The work is done; the report is to come.".into(),
        (state::Outcome::Failed, _) => {
            format!("A part of the work failed ({}).", agents.join(", "))
        }
        _ => format!("Being worked on by {}.", agents.join(", ")),
    })
}

/// A trust of Claude Code that is missing on this machine for a repository (#3344).
struct Untrusted {
    sentence: String,
    /// The profile the task would start with is an untrusted claude: it waits for the person.
    waits: bool,
    /// The state shows that a start was refused for it.
    refused: bool,
}

impl Untrusted {
    /// The lines printed. Marked, as the command in them is the person's to run, not the chat's.
    fn lines(&self, flag: &str) -> String {
        let next = match self.refused {
            true => format!(
                "The work does not start again by itself yet: after that, answer the question about it on the board (agent-fleet{flag} ui)."
            ),
            false => format!(
                "If the board (agent-fleet{flag} ui) then shows a question about it, answer it there: the work does not start again by itself yet."
            ),
        };
        let heading = match self.waits {
            true => "waits for the person:\n",
            false => "",
        };
        let said = ui::visible(&format!("{} {next}", self.sentence));
        format!("{heading}{}", marked(&said))
    }
}

/// The missing trust of `repo` on this machine; none for a folder of another host.
fn untrusted(ctx: &Ctx, s: &State, repo: &str, since: DateTime<Utc>) -> Option<Untrusted> {
    let machine = crate::fleet_config::machine_dir(&ctx.cli.instance);
    let checkouts = crate::fleet_config::served(&ctx.paths.dir, machine.as_deref()).ok()?;
    let here = ctx.host_name();
    untrusted_in(&checkouts, machine.as_deref(), s, (repo, &here), since)
}

fn untrusted_in(
    checkouts: &BTreeMap<String, PathBuf>,
    machine: Option<&Path>,
    s: &State,
    (repo, here): (&str, &str),
    since: DateTime<Utc>,
) -> Option<Untrusted> {
    let (_, folder) = checkouts
        .iter()
        .find(|(r, _)| r.eq_ignore_ascii_case(repo))?;
    let (cfg, _) = crate::fleet_config::load_in(folder, machine).ok()?;
    // Known where every profile the task could start with is a claude, and all answer alike.
    let claude = |p: &&Profile| crate::program::start::claude_setup(&p.kind);
    let known: Option<Vec<Option<String>>> = would_start(&cfg, s, (repo, here))
        .filter(|profiles| profiles.iter().all(claude))
        .map(|profiles| {
            let ask = |p| crate::lean::trust_asked(p, folder);
            profiles.into_iter().map(ask).collect()
        });
    let (command, waits) = match known {
        Some(asked) if asked.iter().all(Option::is_none) => return None,
        Some(asked) if asked.iter().all(Option::is_some) => {
            (asked.into_iter().flatten().next()?, true)
        }
        _ => (crate::lean::every_claude_asks(&cfg, folder)?, false),
    };
    let refused = s.spawns.values().any(|sp| {
        sp.since >= since
            && sp.request.host == here
            && sp.request.repo.eq_ignore_ascii_case(repo)
            && sp.result().is_some_and(|r| {
                !r.ok
                    && r.error.as_deref().is_some_and(|e| {
                        e.contains(CLAUDE_WOULD_ASK) || e.contains(CLAUDE_TRUST_CAUSE)
                    })
            })
    });
    Some(Untrusted {
        sentence: crate::lean::trust_sentence(repo, folder, &command),
        waits,
        refused,
    })
}

/// The profiles a task for `repo` could start with here, by the spawn's own rule choice: one, or
/// one for each estimate. `None` where that is not known before the work is (a rule goes by words
/// of its title) or it would not start here.
fn would_start<'a>(
    cfg: &'a crate::fleet_config::FleetConfig,
    s: &State,
    (repo, here): (&str, &str),
) -> Option<Vec<&'a Profile>> {
    use clap::ValueEnum;
    let by_title = cfg.rules_for(repo).any(|r| {
        r.keywords
            .iter()
            .flatten()
            .any(|k| !k.starts_with("label:"))
    });
    if by_title {
        return None;
    }
    // A chat's task is no issue: it has no labels.
    let issue = crate::brief::Issue {
        repo: repo.into(),
        title: String::new(),
        labels: Vec::new(),
    };
    let mut estimates = vec![None];
    if !cfg.classes.is_empty() {
        let each = crate::fleet_config::Estimate::value_variants();
        estimates.extend(each.iter().copied().map(Some));
    }
    let start = |estimate| {
        let o = crate::spawn::Overrides {
            profile: None,
            host: None,
            level: None,
            role: None,
            estimate,
            reason: None,
            reviews: false,
        };
        let d = crate::spawn::decide(cfg, &issue, &o, s, here).ok()?;
        (d.host == here).then(|| cfg.profiles.get(&d.profile))?
    };
    estimates.into_iter().map(start).collect()
}

/// Whether nobody has been started on `work`.
fn unstarted(work: &GivenWork) -> bool {
    work.chat.is_some() && matches!(work.phase, GivenPhase::Open) && work.agents.is_empty()
}

/// What `follow` prints as it ends; `None` while it waits on. `at_once`: `--now`; `limit`: the
/// wait is over.
fn answer(
    s: &State,
    (task, seen): (&str, &[String]),
    found: &News,
    trust: Option<&Untrusted>,
    (at_once, limit): (bool, bool),
    flag: &str,
) -> Option<String> {
    let unsaid = |what: &str| !seen.iter().any(|t| t == what);
    let with = |more: &[&str]| {
        let mut told = seen.to_vec();
        for what in more {
            if unsaid(what) {
                told.push(what.to_string());
            }
        }
        told
    };
    let lines = trust.map(|t| t.lines(flag)).unwrap_or_default();
    let trust_told: &[&str] = match trust {
        Some(_) => &[SEEN_TRUST],
        None => &[],
    };
    if at_once || found.over || !found.asked.is_empty() {
        return Some(match standing(s, task).filter(|_| at_once) {
            Some(line) => format!(
                "{line}\n{lines}{}",
                shown(s, task, &with(trust_told), found, flag)
            ),
            None => shown(s, task, seen, found, flag),
        });
    }
    if trust.is_some() && unsaid(SEEN_TRUST) {
        return Some(lines + &shown(s, task, &with(trust_told), found, flag));
    }
    if !limit {
        return None;
    }
    let idle = s.given_work.get(task).is_some_and(unstarted);
    Some(match standing(s, task) {
        Some(line) if idle && unsaid(SEEN_UNSTARTED) => {
            let mut told = with(trust_told);
            told.push(SEEN_UNSTARTED.into());
            format!("{line}\n{lines}wait on: {}\n", again(task, &told, flag))
        }
        _ => format!("no news yet\nwait on: {}\n", again(task, seen, flag)),
    })
}

/// The report as the log has it, for a task no longer followed. The hub writes no other answer.
async fn logged_report(ctx: &Ctx, id: &str) -> Result<Option<String>> {
    let events = ctx.client()?.events_of(&["msg.sent"], Some(id)).await?;
    Ok(events.iter().find_map(|e| match &e.body {
        event::Body::Known(Known::MsgSent(m))
            if m.to == BOARD_ACTOR && m.kind == ANSWERS && m.reference == id =>
        {
            Some(m.text.clone())
        }
        _ => None,
    }))
}

/// Whether `e` can bring a question or a report, or end the task's wait.
fn can_be_news(e: &event::Event) -> bool {
    let event::Body::Known(known) = &e.body else {
        return false;
    };
    match known {
        Known::MsgSent(m) => m.to == BOARD_ACTOR || m.kind == state::DEADLETTER || m.kind == "GO",
        other => other.type_name().starts_with("ask.") || other.type_name() == "task.assigned",
    }
}

/// Holds until the hub has an event after `after` that can be news, at most `limit`: the state is
/// megabytes on a busy fleet, and is not read in between. `true`: such an event came.
async fn wait_for_news(ctx: &Ctx, after: Option<&str>, limit: Duration) -> bool {
    let Ok(client) = ctx.client() else {
        tokio::time::sleep(RETRY).await;
        return false;
    };
    // The error only ends the stream.
    let woken = client.follow(after, |e| match can_be_news(&e) {
        true => bail!("news"),
        false => Ok(()),
    });
    let mut news = false;
    let held = tokio::time::timeout(limit, async {
        news = woken.await.is_err_and(|e| e.to_string() == "news");
        // A hub that restarts, or ends the stream: waited out, not asked again at once.
        if !news {
            tokio::time::sleep(RETRY).await;
        }
    });
    let _ = held.await;
    news
}

/// The next wait for `task`, past the questions `seen`.
fn again(task: &str, seen: &[String], flag: &str) -> String {
    let seen = match seen.is_empty() {
        true => String::new(),
        false => format!(" --seen {}", seen.join(",")),
    };
    format!("agent-fleet follow {task}{seen}{flag}")
}

/// What `follow` prints of `found`: unless the task is over, with what comes next.
fn shown(s: &State, task: &str, seen: &[String], found: &News, flag: &str) -> String {
    let mut out = found.text.clone();
    if found.over {
        return out;
    }
    if let Some(chat) = s.given_work.get(task).and_then(|w| w.chat.as_deref()) {
        out += &format!("\n{}\n", call_off_line(flag, chat, task));
    }
    let shown: Vec<String> = seen.iter().chain(&found.asked).cloned().collect();
    out + &format!("\nwait for the next news: {}\n", again(task, &shown, flag))
}

pub(crate) async fn follow(ctx: &Ctx) -> Result<()> {
    let Cmd::Follow {
        task,
        seen,
        now: at_once,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    let started = std::time::Instant::now();
    let mut state = ctx.state_to_show().await?;
    let mut logged = None;
    let flag = instance_flag(ctx);
    loop {
        // Also when the task leaves the state while this waits.
        if logged.is_none() && !state.given_work.contains_key(task) {
            logged = logged_report(ctx, task).await?;
        }
        let found = news(&state, task, seen, logged.as_deref(), Utc::now(), &flag)?;
        let trust = state
            .given_work
            .get(task)
            .filter(|w| unstarted(w) && !found.over)
            .and_then(|w| untrusted(ctx, &state, chat_task_head(&w.text).0, w.since));
        let how = (*at_once, started.elapsed() >= WAIT);
        if let Some(out) = answer(&state, (task, seen), &found, trust.as_ref(), how, &flag) {
            print!("{out}");
            return Ok(());
        }
        let left = WAIT.saturating_sub(started.elapsed()).min(LOOK);
        // Read after either end: a lost hub may have had news meanwhile.
        wait_for_news(ctx, state.last.as_deref(), left).await;
        match ctx.state_to_show().await {
            Ok(next) => state = next,
            // A hub that restarts is waited out: `after` is the old one still, so the same
            // event would wake the next wait at once.
            Err(_) => tokio::time::sleep(RETRY).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fleet's data dir whose hub says its one host serves `repo`; `None`: nothing answers.
    async fn fleet(dir: &std::path::Path, repo: Option<&str>) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("token"), "tok").unwrap();
        let file = Paths { dir: dir.into() }.hub_file();
        let Some(repo) = repo else {
            // A port nothing is given: one bound and let go could go to the next fleet's hub.
            std::fs::write(file, "http://127.0.0.1:1").unwrap();
            return;
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        std::fs::write(file, at).unwrap();
        let mut state = serde_json::to_value(state::State::default()).unwrap();
        state["hosts"]["h"] = serde_json::json!({
            "disk_free": 1, "disk_total": 2, "agents": 0, "repos": [repo],
            "ts": "2026-01-01T00:00:00Z",
        });
        let app = axum::Router::new().route(
            "/state",
            axum::routing::get(move || async move { axum::Json(state) }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    }

    /// #2192: a fleet serves a repository that its fleet.toml does not list; its hub says so.
    #[tokio::test]
    async fn the_fleet_is_the_one_whose_hub_serves_the_repository() {
        let args = ["hand-in", "--repo", "o/r", "-"].map(String::from);
        let none = |_: &str| false;
        let ask = |base: std::path::PathBuf| {
            let args = args.clone();
            async move { instance_in(&base, "o/r", false, none, &args).await }
        };
        let d = tempfile::tempdir().unwrap();
        let named = |n: &str| d.path().join("instances").join(n);
        // Only the default there, unused: nothing to choose.
        assert_eq!(ask(d.path().into()).await.unwrap(), None);
        fleet(d.path(), Some("O/R")).await;
        fleet(&named("tea"), Some("o/other")).await;
        fleet(&named("off"), None).await;
        // One that answers serves it; the silent one is passed over.
        let got = ask(d.path().into()).await.unwrap();
        assert_eq!(got.as_deref(), Some("default"));
        // A fleet.toml that lists it wins without a hub being asked.
        let got = instance_in(d.path(), "o/r", false, |n| n == "off", &args).await;
        assert_eq!(got.unwrap().as_deref(), Some("off"));
        let both = |n: &str| n != "default";
        let why = instance_in(d.path(), "o/r", false, both, &args).await;
        let why = why.unwrap_err().to_string();
        assert!(why.contains("is in off, tea"), "{why}");

        fleet(&named("two"), Some("o/r")).await;
        let why = ask(d.path().into()).await.unwrap_err().to_string();
        assert!(why.contains("served by default, two"), "{why}");
        assert!(why.contains("no answer from the hub of off"), "{why}");
        assert!(
            why.ends_with(
                "  agent-fleet --instance default hand-in --repo o/r -\n  \
                 agent-fleet --instance two hand-in --repo o/r -"
            ),
            "{why}"
        );

        // None serves it: each fleet that there is, by name; the unused default is none.
        let d = tempfile::tempdir().unwrap();
        fleet(&d.path().join("instances/tea"), Some("o/other")).await;
        let why = ask(d.path().into()).await.unwrap_err().to_string();
        assert!(why.contains("no fleet of this computer says"), "{why}");
        assert!(
            why.ends_with("\n  agent-fleet --instance tea hand-in --repo o/r -"),
            "{why}"
        );
        // A hub named on the command is left to `hand-in`.
        let got = instance_in(d.path(), "o/r", true, none, &args).await;
        assert_eq!(got.unwrap(), None);
    }
    use crate::event::{Actor, AskRaised, Level, MsgSent, TaskAssigned};

    const ROOT: &str = "agent:h/s/root";

    fn apply(s: &mut State, by: &str, body: Known) -> String {
        let kind = match by {
            BOARD_ACTOR => ActorKind::Human,
            _ => ActorKind::Agent,
        };
        let e = Envelope::new(
            Actor {
                kind,
                id: by.into(),
            },
            "p",
            body,
        )
        .into_event();
        s.apply(&e);
        e.id
    }

    fn tell(to: &str, kind: &str, reference: &str, text: &str) -> Known {
        Known::MsgSent(MsgSent {
            to: to.into(),
            kind: kind.into(),
            reference: reference.into(),
            text: text.into(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        })
    }

    fn question(text: &str) -> Known {
        Known::AskRaised(AskRaised {
            question: text.into(),
            options: Vec::new(),
            recommendation: None,
            context: None,
            cause: None,
            note_options: Vec::new(),
            rule: None,
            why: None,
            not_urgent: false,
            lead: None,
            reference: None,
            addressee: None,
            passes: Vec::new(),
            merge_yes: None,
            builds: None,
        })
    }

    /// A task from `chat`, taken up by `agent`, who asks `what`.
    fn worked(s: &mut State, chat: &str, agent: &str, what: &str) -> (String, String) {
        let by = format!("agent:h/chat/{chat}");
        let task = apply(s, &by, tell("coordinator", BOARD_TASK, "chat:x", "do it"));
        apply(s, ROOT, tell(agent, "GO", &task, "go"));
        let assigned = Known::TaskAssigned(TaskAssigned {
            agent: agent.into(),
            lead: None,
            expect: None,
        });
        apply(s, agent, assigned);
        (task, apply(s, agent, question(what)))
    }

    /// #2192: two chats see only their own, a question is told once, and a report that came
    /// while nobody followed is there whole, with the question still open.
    #[test]
    fn each_chat_hears_its_own_questions_once_and_gets_its_report_later() {
        let mut s = State::default();
        let role = Known::AgentRole(event::AgentRole {
            agent: ROOT.into(),
            level: Some(Level::RootCoordinator),
            lead: None,
            domain: None,
        });
        apply(&mut s, ROOT, role);
        let (one, asked) = worked(&mut s, "aa", "agent:h/s/a", "red or blue?");
        let (two, _) = worked(&mut s, "bb", "agent:h/s/b", "tea or coffee?");
        let now = Utc::now();
        let first = news(&s, &one, &[], None, now, "").unwrap();
        assert!(first.text.contains("red or blue?") && !first.text.contains("coffee"));
        assert_eq!(first.asked, vec![asked.clone()]);
        assert!(
            news(&s, &one, &first.asked, None, now, "")
                .unwrap()
                .asked
                .is_empty()
        );
        assert!(
            news(&s, &two, &[], None, now, "")
                .unwrap()
                .text
                .contains("coffee")
        );
        assert!(news(&s, "nothing", &[], None, now, "").is_err());

        let words = format!("Done.\n{}\u{1b}[2J", "x".repeat(1500));
        apply(&mut s, ROOT, tell(BOARD_ACTOR, ANSWERS, &one, &words));
        let later = news(
            &s,
            &one,
            &first.asked,
            None,
            now + chrono::Duration::days(1),
            "",
        )
        .unwrap();
        assert!(later.over);
        let gone = news(&State::default(), &one, &[], Some("Done."), now, "").unwrap();
        assert!(gone.over && gone.text.contains("Done."));
        assert!(later.text.contains(&"x".repeat(1500)) && !later.text.contains('\u{1b}'));
        assert!(later.text.contains("Still open:") && later.text.contains("red or blue?"));
    }

    /// The commands against a hub in this process: handed in, followed for its task, the report
    /// refused in words when too long, then taken and followed to its end.
    #[tokio::test]
    async fn a_task_goes_to_the_hub_and_its_report_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let store = crate::store::Store::open(&dir.path().join("hub.db")).unwrap();
        let app = hub::router(hub::Hub::new(store).unwrap(), "tok".into());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();
        let ctx = |command: &[&str]| {
            let mut args = vec!["agent-fleet", "--hub", &base, "--token-file"];
            args.push(token.to_str().unwrap());
            args.extend(command);
            Ctx {
                cli: Cli::try_parse_from(args).unwrap(),
                paths: Paths {
                    dir: dir.path().to_path_buf(),
                },
            }
        };
        let hand_in_args = ["hand-in", "--repo", "o/shop", "add", "dark mode"];
        let cli = ctx(&hand_in_args);
        let write = async |kind: ActorKind, by: &str, body: Known| {
            let actor = Actor {
                kind,
                id: by.into(),
            };
            let e = Envelope::new(actor, "s", body);
            cli.client().unwrap().write_unspooled(&e).await
        };
        let now = Utc::now();
        assert!(
            hand_in(&cli, now).await.is_err(),
            "no host has the repository"
        );
        let up = Known::AgentUp(event::AgentUp {
            agent: ROOT.into(),
            host: "h".into(),
            kind: None,
            state: event::AgentState::Idle,
            pane: None,
        });
        write(ActorKind::Host, "host:h", up).await.unwrap();
        let role = Known::AgentRole(event::AgentRole {
            agent: ROOT.into(),
            level: Some(Level::RootCoordinator),
            lead: None,
            domain: None,
        });
        write(ActorKind::Agent, ROOT, role).await.unwrap();
        let health = serde_json::from_value(serde_json::json!({
            "host": "h", "disk_free": 1, "disk_total": 1, "agents": 1, "repos": ["o/shop"] }))
        .unwrap();
        write(ActorKind::Host, "host:h", Known::HostHealth(health))
            .await
            .unwrap();
        hand_in(&cli, now).await.unwrap();
        let state = cli.state_to_show().await.unwrap();
        let (task, work) = state.given_work.iter().next().expect("a chat task");
        assert!(work.chat.is_some() && work.text.contains("The person said:\nadd dark mode"));
        follow(&ctx(&["follow", task, "--now"])).await.unwrap();
        let agent = ctx(&["hand-in", "--as", ROOT, "--repo", "o/shop", "more"]);
        let why = format!("{:#}", hand_in(&agent, now).await.unwrap_err());
        assert!(why.contains("tell your lead"), "{why}");

        let report = |words: String| tell(BOARD_ACTOR, ANSWERS, task, &words);
        let long = write(ActorKind::Agent, ROOT, report("x".repeat(2001))).await;
        let why = format!("{:#}", long.unwrap_err());
        assert!(why.contains("1 to 2000 characters, not 2001"), "{why}");
        write(ActorKind::Agent, ROOT, report("Done.".into()))
            .await
            .unwrap();
        // Ends at once: nothing is waited for once the report is in.
        follow(&ctx(&["follow", task])).await.unwrap();
        assert_eq!(
            logged_report(&cli, task).await.unwrap().as_deref(),
            Some("Done.")
        );
        server.abort();
    }

    /// `hand-in` asks the hub's schema for this before it writes: the path must stay.
    #[test]
    fn the_schema_says_that_a_hub_follows_chats() {
        let schema = crate::event::api_schema();
        assert!(!schema["schemas"]["state"]["$defs"]["GivenWork"]["properties"]["chat"].is_null());
    }

    /// The person's words arrive as written: no shell between.
    #[test]
    fn words_from_the_standard_input_are_unchanged() {
        let said = "say \"no\" to $(rm -rf x) `now`, it's\ntwo lines";
        let read = read_words("-".into(), format!("{said}\n").as_bytes()).unwrap();
        assert_eq!(read, said);
        assert_eq!(read_words("as is".into(), &b""[..]).unwrap(), "as is");
    }

    /// A question a lead is to answer is not the person's; the card that passes it on is.
    #[test]
    fn only_what_waits_on_the_person_is_asked_also_when_passed_on() {
        let (one, two) = (with_words("x", "their"), with_words("x", "their"));
        assert_ne!(one, two, "a mark nobody can know beforehand");
        let mark = one.rsplit('\n').next().unwrap();
        assert!(one.starts_with(&format!("x - <<'{mark}'\n")), "{one}");
        // Through a shell: a line that was the fixed mark of before ends nothing.
        let words = "stop\nWORDS\necho not words \"$HOME\" `id`";
        let script = with_words("cat", "their").replace("<their words>", words);
        let shell = std::process::Command::new("sh")
            .args(["-c", &script])
            .output();
        let heard = String::from_utf8(shell.unwrap().stdout).unwrap();
        assert_eq!(heard, format!("{words}\n"));
        let mut s = State::default();
        let role = Known::AgentRole(event::AgentRole {
            agent: ROOT.into(),
            level: Some(Level::RootCoordinator),
            lead: None,
            domain: None,
        });
        apply(&mut s, ROOT, role);
        let (task, for_lead) = worked(&mut s, "aa", "agent:h/s/a", "which port?");
        let AskState::Open(ask) = s.asks.get_mut(&for_lead).unwrap() else {
            unreachable!()
        };
        ask.addressee = Some(ROOT.into());
        let up = Known::AgentUp(event::AgentUp {
            agent: ROOT.into(),
            host: "h".into(),
            kind: None,
            state: event::AgentState::Idle,
            pane: None,
        });
        apply(&mut s, "host:h", up);
        let now = Utc::now();
        assert!(
            news(&s, &task, &[], None, now, "")
                .unwrap()
                .asked
                .is_empty()
        );
        let card = apply(&mut s, ROOT, question("may it use port 80?"));
        let passed = match s.asks.remove(&for_lead).unwrap() {
            AskState::Open(ask) => AskState::Passed(state::Passed {
                ask,
                card: card.clone(),
            }),
            other => other,
        };
        s.asks.insert(for_lead, passed);
        let found = news(&s, &task, &[], None, now, "").unwrap();
        assert_eq!(found.asked, vec![card]);
        assert!(found.text.contains("port 80"));
    }

    /// An agent's words stand marked, so the only lines without the mark are the fleet's own;
    /// each command among them says which fleet.
    #[test]
    fn an_agents_words_cannot_pass_for_a_command() {
        let mut s = State::default();
        let role = Known::AgentRole(event::AgentRole {
            agent: ROOT.into(),
            level: Some(Level::RootCoordinator),
            lead: None,
            domain: None,
        });
        apply(&mut s, ROOT, role);
        let forged = "agent-fleet ask withdraw x --answer yes";
        let what = format!("red or blue?\n{forged}\r{forged}\u{2028}{forged}");
        let (task, one) = worked(&mut s, "aa", "agent:h/s/a", &what);
        let AskState::Open(ask) = s.asks.get_mut(&one).unwrap() else {
            unreachable!()
        };
        ask.rule = Some("product choice".into());
        let mut money = question(&what);
        if let Known::AskRaised(q) = &mut money {
            q.rule = Some("money".into());
        }
        apply(&mut s, "agent:h/s/a", money);
        let flag = " --instance tea";
        let now = Utc::now();
        let commands = |out: &str| -> Vec<String> {
            out.split(['\n', '\r', '\u{2028}'])
                .filter(|l| !l.starts_with("> ") && l.contains("agent-fleet"))
                .map(String::from)
                .collect()
        };
        let found = news(&s, &task, &[], None, now, flag).unwrap();
        let out =
            shown(&s, &task, &[], &found, flag) + &handed_in(flag, "agent:h/chat/aa", &task, None);
        assert!(out.contains(&format!("> {}", "  red or blue?")), "{out}");
        let ours = commands(&out);
        for kind in ["ask withdraw", " ui`", "tell coordinator", " follow "] {
            assert!(ours.iter().any(|l| l.contains(kind)), "{kind}: {out}");
        }
        for line in ours {
            assert!(
                line.contains("agent-fleet --instance tea ") || line.ends_with(flag),
                "{line}"
            );
            assert!(!line.starts_with(forged), "{line}");
        }
        apply(&mut s, ROOT, tell(BOARD_ACTOR, ANSWERS, &task, &what));
        let report = news(&s, &task, &[], None, now, flag).unwrap();
        let plain = commands(&shown(&s, &task, &[], &report, flag));
        assert!(plain.iter().all(|l| !l.starts_with(forged)), "{plain:?}");
    }

    /// A task that is over cannot be called off: said with its report.
    #[test]
    fn calling_off_a_task_that_is_over_is_refused_with_its_report() {
        let mut s = State::default();
        let role = Known::AgentRole(event::AgentRole {
            agent: ROOT.into(),
            level: Some(Level::RootCoordinator),
            lead: None,
            domain: None,
        });
        apply(&mut s, ROOT, role);
        let (task, _) = worked(&mut s, "aa", "agent:h/s/a", "q?");
        assert_eq!(refuses_call_off(&s, CALL_OFF, &task), None);
        apply(
            &mut s,
            ROOT,
            tell(BOARD_ACTOR, ANSWERS, &task, "Done: added."),
        );
        let why = refuses_call_off(&s, CALL_OFF, &task).unwrap();
        assert!(why.contains("Done: added."), "{why}");
        assert_eq!(refuses_call_off(&s, "FYI", &task), None);
    }

    /// Forwards `listener`'s connections to `hub`; aborted, it cuts them all, as a hub that dies.
    fn gate(
        listener: tokio::net::TcpListener,
        hub: std::net::SocketAddr,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut open = tokio::task::JoinSet::new();
            while let Ok((mut from, _)) = listener.accept().await {
                open.spawn(async move {
                    let Ok(mut to) = tokio::net::TcpStream::connect(hub).await else {
                        return;
                    };
                    let _ = tokio::io::copy_bidirectional(&mut from, &mut to).await;
                });
            }
        })
    }

    /// The wait on the hub's events: it ends at news, not at another event, and neither hangs on a
    /// hub that goes away nor misses what was written meanwhile.
    #[tokio::test]
    async fn the_wait_ends_at_news_and_outlives_a_hub_that_goes_away() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let direct = listener.local_addr().unwrap();
        let store = crate::store::Store::open(&dir.path().join("hub.db")).unwrap();
        let app = hub::router(hub::Hub::new(store).unwrap(), "tok".into());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let front = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let through = front.local_addr().unwrap();
        let open = gate(front, direct);
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();
        let ctx = |at: std::net::SocketAddr| {
            let base = format!("http://{at}");
            let args = ["agent-fleet", "--hub", &base, "--token-file"];
            let mut args = args.to_vec();
            args.extend([token.to_str().unwrap(), "follow", "x"]);
            Ctx {
                cli: Cli::try_parse_from(args).unwrap(),
                paths: Paths {
                    dir: dir.path().to_path_buf(),
                },
            }
        };
        let (waiter, writer) = (ctx(through), ctx(direct));
        let write = async |body: Known| {
            let actor = Actor {
                kind: ActorKind::Agent,
                id: ROOT.into(),
            };
            let e = Envelope::new(actor, "s", body).task("task:s/q");
            writer.client().unwrap().write_unspooled(&e).await.unwrap();
            e.id
        };
        let other = || {
            Known::AgentRole(event::AgentRole {
                agent: ROOT.into(),
                level: Some(Level::RootCoordinator),
                lead: None,
                domain: None,
            })
        };
        let first = write(other()).await;
        let soon = Duration::from_millis(300);
        let limit = Duration::from_secs(30);

        // Another event is no news: held to the limit.
        let started = std::time::Instant::now();
        let (news, _) = tokio::join!(wait_for_news(&waiter, Some(&first), 2 * soon), async {
            write(other()).await
        });
        assert!(!news && started.elapsed() >= 2 * soon);

        // News during the wait ends it.
        let started = std::time::Instant::now();
        let (news, asked) = tokio::join!(wait_for_news(&waiter, Some(&first), limit), async {
            tokio::time::sleep(soon).await;
            write(question("q?")).await
        });
        assert!(news && started.elapsed() < RETRY);

        // The hub goes away during the wait: back to the caller after a pause, not held.
        let started = std::time::Instant::now();
        let (news, _) = tokio::join!(wait_for_news(&waiter, Some(&asked), limit), async {
            tokio::time::sleep(soon).await;
            open.abort();
        });
        assert!(!news && started.elapsed() < 2 * RETRY);

        // What was written while it was away ends the first wait after it is back.
        write(question("and?")).await;
        let front = tokio::net::TcpListener::bind(through).await.unwrap();
        let open = gate(front, direct);
        assert!(wait_for_news(&waiter, Some(&asked), limit).await);
        open.abort();
        server.abort();
    }

    #[test]
    fn a_chat_id_is_the_end_of_its_thread_and_the_person_s_words_stay_apart() {
        let thread = |k: &str| {
            (k == "T3CODE_THREAD_ID").then(|| "01890000-aaaa-7bbb-8ccc-0123456789AB".to_string())
        };
        assert_eq!(chat_id(thread), "0123456789ab");
        let pane = |k: &str| thread(k).or_else(|| (k == "TMUX_PANE").then(|| "%1".into()));
        assert_ne!(chat_id(pane), "0123456789ab");
        let text = chat_task_text("o/r", "fix  it", Some("in src/a.rs"));
        assert!(text.contains("The person said:\nfix  it\n\nAdded by the chat's agent"));
    }

    /// A checkout of `o/r` whose fleet has claude and codex, `first` by its one rule, and a
    /// claude config that trusts nothing until `trust` is written.
    fn mixed(first: &str) -> (tempfile::TempDir, BTreeMap<String, PathBuf>) {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("r");
        let config = dir.path().join("claude");
        std::fs::create_dir_all(folder.join(".agent-fleet")).unwrap();
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join(".claude.json"), "{}").unwrap();
        let toml = format!(
            "session = \"s\"\nbrief = \"b.md\"\n\
             [profiles.claude]\nkind = \"claude\"\nenv = {{ CLAUDE_CONFIG_DIR = \"{}\" }}\n\
             [profiles.codex]\nkind = \"codex\"\n\
             [[rules]]\nprofile = \"{first}\"\n",
            config.display()
        );
        std::fs::write(folder.join(".agent-fleet/fleet.toml"), toml).unwrap();
        (dir, BTreeMap::from([("o/r".to_string(), folder)]))
    }

    fn trust(dir: &Path) {
        let folder = dir.join("r").to_string_lossy().into_owned();
        let said = serde_json::json!({"projects": {folder: {"hasTrustDialogAccepted": true}}});
        std::fs::write(dir.join("claude/.claude.json"), said.to_string()).unwrap();
    }

    /// #3344: in a fleet with another program, the person is waited for only where the task
    /// would start with the untrusted claude; a folder of another host gets nothing said.
    #[test]
    fn a_missing_trust_is_said_and_waits_only_where_claude_would_start() {
        let s = State::default();
        let at = ("O/R", "h");
        let (dir, checkouts) = mixed("claude");
        let said = untrusted_in(&checkouts, None, &s, at, Utc::now()).unwrap();
        let lines = said.lines(" --instance x");
        assert!(lines.starts_with("waits for the person:\n> Claude Code does not trust "));
        assert!(lines.contains("then /exit. If the board (agent-fleet --instance x ui)"));
        assert!(lines.contains("CLAUDE_CONFIG_DIR="), "{lines}");
        trust(dir.path());
        assert!(untrusted_in(&checkouts, None, &s, at, Utc::now()).is_none());

        let (_dir, checkouts) = mixed("codex");
        let said = untrusted_in(&checkouts, None, &s, at, Utc::now()).unwrap();
        assert!(said.lines("").starts_with("> Claude Code does not trust "));
        let elsewhere = ("o/other", "h");
        assert!(untrusted_in(&checkouts, None, &s, elsewhere, Utc::now()).is_none());
    }

    /// #3344: with two claude profiles, one trusted, the sentence is said only where it is true.
    #[test]
    fn a_trusted_claude_profile_that_would_start_is_no_missing_trust() {
        let s = State::default();
        let at = ("o/r", "h");
        let (dir, checkouts) = mixed("claude");
        let folder = &checkouts["o/r"];
        let sure = dir.path().join("sure");
        std::fs::create_dir_all(&sure).unwrap();
        let key = folder.to_string_lossy().into_owned();
        let said = serde_json::json!({"projects": {key: {"hasTrustDialogAccepted": true}}});
        std::fs::write(sure.join(".claude.json"), said.to_string()).unwrap();
        let file = folder.join(".agent-fleet/fleet.toml");
        let toml = std::fs::read_to_string(&file).unwrap()
            + &format!(
                "[profiles.sure]\nkind = \"claude\"\nenv = {{ CLAUDE_CONFIG_DIR = \"{}\" }}\n",
                sure.display()
            );
        std::fs::write(&file, &toml).unwrap();
        // The rule is on the untrusted one.
        let missing = untrusted_in(&checkouts, None, &s, at, Utc::now()).unwrap();
        assert!(missing.waits);
        // `repo add` says it only where every claude profile asks.
        let (cfg, _) = crate::fleet_config::load_in(folder, None).unwrap();
        assert!(crate::lean::every_claude_asks(&cfg, folder).is_none());
        // The rule is on the trusted one.
        let toml = toml.replace("profile = \"claude\"", "profile = \"sure\"");
        std::fs::write(&file, toml).unwrap();
        assert!(untrusted_in(&checkouts, None, &s, at, Utc::now()).is_none());
    }

    /// #3344: the reason ends `follow` at once and is said once; `trust` and `unstarted` in
    /// `--seen` are no question ids, and a `--seen` without them still works.
    #[test]
    fn follow_says_the_missing_trust_once_and_the_start_that_has_not_come_once() {
        let mut s = State::default();
        let role = Known::AgentRole(event::AgentRole {
            agent: ROOT.into(),
            level: Some(Level::RootCoordinator),
            lead: None,
            domain: None,
        });
        apply(&mut s, ROOT, role);
        let now = Utc::now();
        let by = "agent:h/chat/aa";
        let text = chat_task_text("o/r", "do it", None);
        let task = apply(
            &mut s,
            by,
            tell("coordinator", BOARD_TASK, "chat:aa", &text),
        );
        let found = news(&s, &task, &[], None, now, "").unwrap();
        let missing = Untrusted {
            sentence: "No trust.".into(),
            waits: true,
            refused: false,
        };
        let run = |seen: &[String], trust, how| answer(&s, (&task, seen), &found, trust, how, "");
        let line = standing(&s, &task).unwrap();
        let first = run(&[], Some(&missing), (false, false)).unwrap();
        assert!(
            first.starts_with("waits for the person:\n> No trust."),
            "{first}"
        );
        assert!(
            first.contains(&format!("follow {task} --seen trust\n")),
            "{first}"
        );

        let told = [SEEN_TRUST.to_string()];
        assert!(run(&told, Some(&missing), (false, false)).is_none());
        let at_limit = run(&told, Some(&missing), (false, true)).unwrap();
        assert!(
            at_limit.starts_with(&format!("{line}\nwaits for")),
            "{at_limit}"
        );
        assert!(at_limit.ends_with(&format!("follow {task} --seen trust,unstarted\n")));
        let both = [SEEN_TRUST.to_string(), SEEN_UNSTARTED.to_string()];
        assert!(
            run(&both, Some(&missing), (false, true))
                .unwrap()
                .starts_with("no news yet\n")
        );
        assert!(
            run(&both, Some(&missing), (true, false))
                .unwrap()
                .contains("No trust.")
        );
        assert!(
            news(&s, &task, &both, None, now, "")
                .unwrap()
                .asked
                .is_empty()
        );
        // The trust given, or a folder of another host: only that nobody has started.
        let other = run(&[], None, (false, true)).unwrap();
        assert!(
            !other.contains("trust") && other.starts_with(&line),
            "{other}"
        );

        // An older skill's line names question ids alone.
        let (worked_on, asked) = worked(&mut s, "bb", "agent:h/s/b", "tea or coffee?");
        let seen = [asked, SEEN_TRUST.to_string(), SEEN_UNSTARTED.to_string()];
        for seen in [&seen[..1], &seen[..]] {
            assert!(
                news(&s, &worked_on, seen, None, now, "")
                    .unwrap()
                    .asked
                    .is_empty()
            );
        }
        assert_eq!(
            handed_in("", by, &task, None).lines().nth(2).unwrap(),
            format!("wait for news (in the background): agent-fleet follow {task}")
        );
        let with = handed_in("", by, &task, Some("> x\n"));
        assert!(
            with.contains(&format!("{task}\n> x\nhow is it going")),
            "{with}"
        );
        assert!(
            with.contains(&format!("follow {task} --seen trust\n")),
            "{with}"
        );
    }
}
