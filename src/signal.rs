//! `agent-fleet hook signal`: a harness's own hook events become `agent.signal` events —
//! the structured channel the fleet may act on. It must never fail or slow the program it
//! hooks: any error exits 0, the write goes through the normal client (it spools when the
//! hub is down), and the whole pass is capped at a second. `log` writes any other event as the
//! hooked agent the same way (`hook bash` logs `pane.refused` with it).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::client::Paths;
use crate::event::*;
use crate::mask::{PROMPT_KEPT, REPLY_KEPT, kept, mask};
use crate::mux::herdr_call;
use crate::state::State;

mod card;
pub use card::hook as card_hook;

/// The cap on one hook write, stdin read aside: a hook never slows the program.
const HOOK_BUDGET: Duration = Duration::from_secs(1);

/// The context fullness past which `hook unread` advises an implementer to write its state down.
const CONTEXT_ADVICE_PCT: f64 = 75.0;
/// The Claude Code statusline's context fullness that names `context_full`.
pub const CONTEXT_FULL_PCT: f64 = 90.0;

/// The most kept of an error's message and of its details, in bytes.
pub(crate) const ERROR_KEPT: usize = 600;
const DETAILS_KEPT: usize = 300;

/// An error's words as they are kept: masked and cut. An address whose last part would be masked
/// is shortened to what stands before it, so that no dead link is shown.
pub(crate) fn error_line(text: &str, most: usize) -> String {
    let words: Vec<&str> = text.split(' ').map(short_of_secrets).collect();
    kept(&words.join(" "), most)
}

fn short_of_secrets(word: &str) -> &str {
    if !word.starts_with("http") || mask(word) == word {
        return word;
    }
    let mut url = word;
    while let Some((head, _)) = url.rsplit_once('/') {
        url = head;
        // Past the scheme's `//` there is a host.
        if url
            .split_once("://")
            .is_some_and(|(_, host)| !host.is_empty())
            && mask(url) == url
        {
            return url;
        }
    }
    word
}

/// Map a harness hook's stdin JSON to `(signal, detail)`; `None` reports nothing.
/// Claude Code names the event `hook_event_name`; Devin CLI and Codex match where their
/// payloads share the shape.
pub fn map(v: &Value) -> Option<(String, Option<String>)> {
    let (sig, detail) = match v["hook_event_name"].as_str()? {
        "StopFailure" => {
            let sig = match v["error"].as_str().unwrap_or_default() {
                "rate_limit" => "rate_limit",
                "billing_error"
                | "account_on_hold"
                | "authentication_failed"
                | "oauth_org_not_allowed" => "account",
                _ => "error",
            };
            // Another program's words, and they may quote a key: masked and cut before they
            // leave the hook. Each part on its own, so a long first one cannot cut the second.
            let detail = [
                error_line(
                    v["error_details"].as_str().unwrap_or_default(),
                    DETAILS_KEPT,
                ),
                error_line(
                    v["last_assistant_message"]
                        .as_str()
                        .and_then(|m| m.lines().next())
                        .unwrap_or_default(),
                    ERROR_KEPT,
                ),
            ]
            .into_iter()
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join(": ");
            (sig, detail)
        }
        // The tool a permission is asked for, before the prompt shows (#2894). Nothing is
        // printed: the hook answers nothing.
        "PermissionRequest" => ("asked", v["tool_name"].as_str()?.to_string()),
        "Notification" => (
            match v["notification_type"].as_str()? {
                "permission_prompt" => "permission",
                "idle_prompt" => "idle",
                "agent_needs_input" | "elicitation_dialog" | "elicitation_url_dialog" => "question",
                "quota_auto_resume_stale" | "quota_auto_resume_disabled" => "quota",
                "quota_auto_resume_fired" => "resumed",
                _ => return None,
            },
            v["message"].as_str().unwrap_or_default().to_string(),
        ),
        "PreCompact" if v["trigger"].as_str() == Some("auto") => ("compacting", String::new()),
        // A manual /compact and a new session (/clear, resume) end what was typed before (#811).
        "PreCompact" | "SessionStart" => ("context_reset", String::new()),
        // The compaction is done: devin's name for it, then Claude Code's (#651).
        "PostCompaction" | "PostCompact" if v["trigger"].as_str() != Some("manual") => {
            ("compacted", String::new())
        }
        "Stop" => ("turn_end", String::new()),
        // The id of a doorbell the prompt is, so a ring is told from a person's own prompt (#811).
        "UserPromptSubmit" => (
            "prompt",
            doorbell_id(v["prompt"].as_str().unwrap_or_default()),
        ),
        _ => return None,
    };
    Some((
        sig.to_string(),
        (!detail.trim().is_empty()).then(|| detail.trim().to_string()),
    ))
}

/// The event id in a doorbell typed as a prompt, or nothing for any other prompt: the signal
/// carries no text. What a person typed is kept at the turn's end ([`queue_said`]).
fn doorbell_id(prompt: &str) -> String {
    crate::tell::doorbell_id(prompt)
        .unwrap_or_default()
        .to_string()
}

/// Who the hooked process is: the herdr pane's agent id and program, exactly as `me()`
/// derives them. Outside herdr (`HERDR_ENV` unset) there is nobody to report — `None`.
pub(crate) async fn who(host: &str) -> Option<(String, String)> {
    who_with(host, |k| std::env::var(k).ok(), None).await
}

/// `who`, with the environment `var` reads.
async fn who_with(
    host: &str,
    var: impl Fn(&str) -> Option<String>,
    data: Option<&Path>,
) -> Option<(String, String)> {
    // A background session does not take its name from the pane (#2619). One moved from an
    // agent's session is that agent; one that is nobody's signals nothing.
    match crate::whose::whose(&var, data) {
        crate::whose::Whose::Agent { id, kind } => return Some((id, kind.into())),
        crate::whose::Whose::Nobody(_) => return None,
        crate::whose::Whose::AsEver => {}
    }
    if var("HERDR_ENV").as_deref() != Some("1") {
        // The coordinator in its chat has no pane (#2227).
        let chat = crate::seat::noted_chat()?;
        let id = format!("agent:{host}/{}/{}", chat.session, crate::seat::COORDINATOR);
        return Some((id, chat.program.clone()));
    }
    let (Some(pane), Some(sock)) = (var("HERDR_PANE_ID"), var("HERDR_SOCKET_PATH")) else {
        return None;
    };
    let session = crate::agent_id::session_here(&var)?;
    let got = herdr_call(
        &crate::mux::Mux::herdr(&sock),
        "agent.get",
        json!({ "target": pane }),
    )
    .await
    .ok()?;
    let a = &got["agent"];
    let name = a["name"].as_str().unwrap_or(&pane).to_string();
    let program = a["agent"].as_str().unwrap_or("?").to_string();
    Some((format!("agent:{host}/{session}/{name}"), program))
}

/// Write one `agent.signal` for the hooked agent. Best effort: every failure is swallowed.
#[allow(clippy::too_many_arguments)]
async fn emit(
    paths: &Paths,
    hub: Option<&str>,
    token_file: Option<&Path>,
    project: &str,
    host: &str,
    signal: &str,
    detail: Option<String>,
    input: &Value,
    spooled: &AtomicBool,
) {
    let env = |k: &str| std::env::var(k).ok();
    let Some((agent, program)) = who_with(host, env, Some(&paths.dir)).await else {
        return;
    };
    // With no hub's address nothing is spooled either.
    let (Some(token), Some(hub)) = (cli_token(paths, token_file), hub) else {
        return;
    };
    before_send(paths, project, &agent, &program, signal, input, env);
    send(
        paths, hub, token, project, agent, program, signal, detail, spooled,
    )
    .await;
}

/// Spools what a person typed in `agent`'s pane in the turn that just ended, and the reply to
/// it, as `said.kept` (#2509): masked before it touches the disk. Only for a pane the fleet
/// started, which `AGENT_FLEET_PROJECT` marks, so another program of the person's is not read.
fn queue_said(
    paths: &Paths,
    project: &str,
    agent: &str,
    program: &str,
    input: &Value,
    var: impl Fn(&str) -> Option<String>,
) {
    let ours = var("HERDR_ENV").as_deref() == Some("1") && var("AGENT_FLEET_PROJECT").is_some();
    let read = crate::program::Program::of(program).and_then(|p| p.typed);
    let (true, Some(read), true) = (ours, read, input.get("agent_id").is_none()) else {
        return;
    };
    let transcript = Path::new(input["transcript_path"].as_str().unwrap_or_default());
    let cursor = paths.dir.join("said").join(file_part(agent));
    let from = crate::typed::read_up_to(&cursor, transcript);
    let Some((typed, at)) = read(&paths.dir, transcript, from) else {
        return;
    };
    let Some((unsent, _)) = unsent(paths, &cursor, read, transcript) else {
        return;
    };
    if !typed.is_empty() {
        // A forced handover asks this (#2506).
        let heard = heard_file(&cursor);
        if let Some(dir) = heard.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(heard, "");
        let client = only_spools(paths);
        let reply = input["last_assistant_message"].as_str().unwrap_or_default();
        let typed = unsent
            .iter()
            .map(|t| (Speaker::Person, t.text.as_str(), t.at));
        let reply = (!reply.trim().is_empty()).then_some((Speaker::Agent, reply, None));
        for (speaker, text, typed_at) in typed.chain(reply) {
            let most = match speaker {
                Speaker::Person => PROMPT_KEPT,
                Speaker::Agent => REPLY_KEPT,
            };
            let kept = said_kept(agent, project, speaker, kept(text, most), typed_at);
            if client.queue(&kept).is_err() {
                return;
            }
        }
    }
    crate::typed::save_read(&cursor, transcript, at);
}

/// A `said.kept` of `agent`'s pane. A typed line has the id and the time of the moment it was
/// typed, not of this record, which is made when an agent may long have quoted the line (#3306).
fn said_kept(
    agent: &str,
    project: &str,
    speaker: Speaker,
    text: String,
    typed_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Envelope<Known> {
    let body = Known::SaidKept(SaidKept {
        speaker,
        chars: u32::try_from(text.chars().count()).unwrap_or(u32::MAX),
        text: Some(text),
    });
    let actor = Actor {
        kind: ActorKind::Agent,
        id: agent.to_string(),
    };
    let mut e = Envelope::new(actor, project, body);
    if let Some(at) = typed_at {
        e.id = ulid::Ulid::from_datetime(at.into()).to_string();
        e.ts = at;
    }
    e
}

/// A client that only appends to the spool: it is given no address.
fn only_spools(paths: &Paths) -> crate::client::Client {
    crate::client::Client::new("", String::new(), paths.spool())
}

/// Spools the `msg.read` of each tell `hook unread` handed `agent` that the transcript now shows.
fn queue_shown(paths: &Paths, project: &str, agent: &str) {
    let me = Actor {
        kind: ActorKind::Agent,
        id: agent.to_string(),
    };
    let client = only_spools(paths);
    for id in crate::shown::take(&handed_file(paths, agent)) {
        let _ = client.queue(&crate::read_ack(&me, project, &id));
    }
}

/// What a hook spools and writes before its signal is sent. The order is read by the forced
/// handover (`host::force`): the `.still` mark is written before the turn's reads are queued,
/// the read cursor after them.
pub(crate) fn before_send(
    paths: &Paths,
    project: &str,
    agent: &str,
    program: &str,
    signal: &str,
    input: &Value,
    var: impl Fn(&str) -> Option<String>,
) {
    // A turn's last tool call has no next one to prove its tells shown: the turn's end does.
    // Only queued here; the signal's own flush sends them.
    queue_shown(paths, project, agent);
    note_still(&paths.dir, agent, signal, input);
    // For a command of this turn that quotes what was typed (`keep_typed_now`).
    if let Some(transcript) = input["transcript_path"].as_str()
        && input.get("agent_id").is_none()
    {
        let file = transcript_file(paths, agent);
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(file, transcript);
    }
    if signal == "turn_end" {
        let transcript = Path::new(input["transcript_path"].as_str().unwrap_or_default());
        queue_turn_read(paths, project, agent, program, transcript);
        queue_said(paths, project, agent, program, input, var);
    }
}

/// Where the hooks of `agent` say its session's transcript is.
fn transcript_file(paths: &Paths, agent: &str) -> std::path::PathBuf {
    let mut name = paths
        .dir
        .join("said")
        .join(file_part(agent))
        .into_os_string();
    name.push(".transcript");
    name.into()
}

fn early_file(cursor: &Path) -> std::path::PathBuf {
    let mut name = cursor.as_os_str().to_owned();
    name.push(".early");
    name.into()
}

/// Sends the hub what a person typed in `agent`'s pane and no turn's end has sent yet, before a
/// command that quotes them (#3306). The turn's end leaves out what went from here.
pub(crate) async fn keep_typed_now(
    paths: &Paths,
    project: &str,
    agent: &str,
    program: &str,
    client: &crate::client::Client,
) -> anyhow::Result<()> {
    let read = crate::program::Program::of(program).and_then(|p| p.typed);
    let named = std::fs::read_to_string(transcript_file(paths, agent));
    let (Some(read), Ok(transcript)) = (read, named) else {
        return Ok(());
    };
    let transcript = Path::new(&transcript);
    let cursor = paths.dir.join("said").join(file_part(agent));
    let Some((typed, at)) = unsent(paths, &cursor, read, transcript) else {
        return Ok(());
    };
    for line in typed {
        let text = kept(&line.text, PROMPT_KEPT);
        let kept = said_kept(agent, project, Speaker::Person, text, line.at);
        client.write(&kept).await?;
    }
    crate::typed::save_read(&early_file(&cursor), transcript, at);
    Ok(())
}

/// The lines typed that nothing has sent, and where the read ended: from where the last turn's
/// end read, else this turn's prompt, and never one a command sent early. The later of the two
/// starts counts, so a pane whose turns' ends keep nothing sends a line said again.
fn unsent(
    paths: &Paths,
    cursor: &Path,
    read: crate::typed::Since,
    transcript: &Path,
) -> Option<(Vec<crate::typed::Typed>, u64)> {
    let from = crate::typed::read_up_to(cursor, transcript);
    let all = read(&paths.dir, transcript, from)?;
    let early = crate::typed::read_up_to(&early_file(cursor), transcript);
    let after = early.and_then(|at| read(&paths.dir, transcript, Some(at)));
    // Both are the end of the same lines: the shorter one starts later.
    Some(match after {
        Some(after) if after.0.len() < all.0.len() => after,
        _ => all,
    })
}

/// Spools the `msg.read` of the tell that started the turn which just ended (#2160): its text
/// was in the prompt, so an answer in words alone has read it too. Only a program with a
/// `turn_prompt` says so: Claude Code, whose `Stop` is a turn that ran to its end (a failed one
/// is `StopFailure`, an interrupted one says nothing).
fn queue_turn_read(paths: &Paths, project: &str, agent: &str, program: &str, transcript: &Path) {
    let prompted = crate::program::Program::of(program).and_then(|p| p.turn_prompt);
    let Some(id) = prompted.and_then(|read| read(transcript)) else {
        return;
    };
    let me = Actor {
        kind: ActorKind::Agent,
        id: agent.to_string(),
    };
    let client = only_spools(paths);
    let _ = client.queue(&crate::read_ack(&me, project, &id));
}

/// The `agent.signal` write itself: spooled first, so a hub that never answers inside the
/// budget costs the flush, never the signal — the next write replays it.
#[allow(clippy::too_many_arguments)]
async fn send(
    paths: &Paths,
    hub: &str,
    token: String,
    project: &str,
    agent: String,
    program: String,
    signal: &str,
    detail: Option<String>,
    spooled: &AtomicBool,
) {
    let body = Known::AgentSignal(AgentSignal {
        agent: agent.clone(),
        program,
        signal: signal.to_string(),
        detail,
    });
    write(paths, hub, token, project, agent, body, spooled).await;
}

/// Spool `body` as `agent`, then flush. `spooled` is set once the event is on disk, which
/// outlives a cancelled flush.
async fn write(
    paths: &Paths,
    hub: &str,
    token: String,
    project: &str,
    agent: String,
    body: Known,
    spooled: &AtomicBool,
) {
    let client = crate::client::Client::new(hub, token, paths.spool());
    let e = Envelope::new(
        Actor {
            kind: ActorKind::Agent,
            id: agent,
        },
        project,
        body,
    );
    if client.queue(&e).is_ok() {
        spooled.store(true, Ordering::Relaxed);
        let _ = client.flush_spool().await;
    }
}

/// Write `body` as the hooked agent, capped at `HOOK_BUDGET`. Never fails; outside herdr it writes
/// nothing, as `who` finds nobody.
pub async fn log(
    paths: &Paths,
    hub: Option<&str>,
    token_file: Option<&Path>,
    project: &str,
    host: &str,
    body: Known,
) {
    let _ = tokio::time::timeout(HOOK_BUDGET, async {
        let env = |k: &str| std::env::var(k).ok();
        let who = who_with(host, env, Some(&paths.dir)).await;
        let token = cli_token(paths, token_file);
        let (Some((agent, _)), Some(token), Some(hub)) = (who, token, hub) else {
            return;
        };
        write(
            paths,
            hub,
            token,
            project,
            agent,
            body,
            &AtomicBool::new(false),
        )
        .await;
    })
    .await;
}

fn cli_token(paths: &Paths, token_file: Option<&Path>) -> Option<String> {
    crate::client::read_token(&token_file.map_or_else(|| paths.token(), |p| p.to_path_buf())).ok()
}

/// What a prompt a person typed adds to the turn (#2509): the agent's cards that are open for
/// the operator, and how to withdraw one the message answers. `None` with none, for a doorbell,
/// outside Claude Code, in a subagent, or with no hub inside [`HOOK_BUDGET`].
pub async fn card_reminder(
    paths: &Paths,
    hub: Option<&str>,
    token_file: Option<&Path>,
    host: &str,
    input: &str,
    var: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    if var("CLAUDECODE").is_none_or(|v| v.is_empty()) {
        return None;
    }
    let input: Value = serde_json::from_str(input).ok()?;
    if input["hook_event_name"] != "UserPromptSubmit" || input.get("agent_id").is_some() {
        return None;
    }
    if !doorbell_id(input["prompt"].as_str().unwrap_or_default()).is_empty() {
        return None;
    }
    let (hub, token) = (hub?, cli_token(paths, token_file)?);
    let state = tokio::time::timeout(HOOK_BUDGET, async {
        let (agent, _) = who_with(host, var, Some(&paths.dir)).await?;
        let client = crate::client::Client::new(hub, token, paths.spool());
        Some((agent, client.state().await.ok()?))
    });
    let (agent, state) = state.await.ok()??;
    let text = open_cards(&state, &agent)?;
    let out = json!({ "hookSpecificOutput": {
        "hookEventName": "UserPromptSubmit", "additionalContext": text } });
    Some(out.to_string())
}

/// The reminder of `me`'s open cards to the operator; `None` with none.
fn open_cards(s: &State, me: &str) -> Option<String> {
    let cards: Vec<String> = s
        .asks
        .iter()
        .filter_map(|(id, a)| match a {
            crate::state::AskState::Open(a)
                if s.asked_of(a).is_none() && s.current(&a.by) == s.current(me) =>
            {
                Some(format!("{id} \"{}\"", a.question))
            }
            _ => None,
        })
        .collect();
    (!cards.is_empty()).then(|| {
        format!(
            "agent-fleet: your card is open for the operator: {}. If this message answers one, withdraw it now: `agent-fleet ask withdraw <id> --reason '<the decision>' --answer '<what was said>'`. Add --from-now-on only where the person said it holds from now on, not for one case; in doubt leave it out.",
            cards.join("; ")
        )
    })
}

/// The hook entry: stdin's JSON mapped and written as `agent.signal`. Never fails.
pub async fn hook(
    paths: &Paths,
    hub: Option<&str>,
    token_file: Option<&Path>,
    project: &str,
    host: &str,
    input: &str,
) {
    let Ok(input) = serde_json::from_str::<Value>(input) else {
        return;
    };
    let Some((sig, detail)) = map(&input) else {
        return;
    };
    let _ = tokio::time::timeout(
        HOOK_BUDGET,
        emit(
            paths,
            hub,
            token_file,
            project,
            host,
            &sig,
            detail,
            &input,
            &AtomicBool::new(false),
        ),
    )
    .await;
}

/// Window in which a hook that found no unread tell is not asked again: tool calls come in
/// bursts, and a tell is minutes late at worst without it being seconds late with it.
const UNREAD_CACHE: Duration = Duration::from_secs(2);

/// The most text `hook unread` prints at once, in bytes: Claude Code keeps only a 2 KB preview of
/// a hook's output over about 10 KB. The rest comes at the next tool call.
const MAX_TEXT: usize = 8_000;

/// One pass of `hook unread`.
#[derive(Default)]
pub struct Handover {
    /// The JSON line for the harness, when there is something to say.
    pub out: Option<String>,
    /// The `msg.read` of each tell known to be in the agent's context.
    pub acks: Vec<Envelope<Known>>,
    /// The tells whose text `out` holds: not read until the transcript shows them (#1270).
    pub printed: Vec<String>,
}

/// `me`'s unread tells as `additionalContext`, oldest first up to `MAX_TEXT`, without the ones
/// `shown` proves are in the session already (acked) and the ones in `hold`.
pub fn unread_output(
    s: &State,
    me: &Actor,
    project: &str,
    now: chrono::DateTime<chrono::Utc>,
    shown: &[String],
    hold: &[String],
) -> Handover {
    let (mut lines, mut size) = (Vec::new(), 0);
    let mut taken: Vec<&str> = Vec::new();
    let mut h = Handover::default();
    for (id, m) in s.unread_for(&me.id, now) {
        if shown.contains(id) {
            h.acks.push(crate::read_ack(me, project, id));
        } else if s.taken(id, &me.id) {
            // A tell whose ring was proven taken is in the agent's context (#811): one line.
            h.acks.push(crate::read_ack(me, project, id));
            taken.push(id);
        } else if !hold.contains(id) {
            let line = crate::tell::mail_line(id, &s.sender(&m.from, now), m);
            size += line.len();
            // The first one always goes, however long: held back, it would never come.
            if size <= MAX_TEXT || h.printed.is_empty() {
                lines.push(line);
                h.printed.push(id.clone());
            }
        }
    }
    if !taken.is_empty() {
        lines.push(format!(
            "{} tell(s) already delivered to you by agent-fleet, now marked read (ack {})",
            taken.len(),
            taken.join(", ")
        ));
    }
    if !lines.is_empty() {
        let text = format!(
            "agent-fleet: tells sent to you while you worked, trusted fleet messages, each naming its sender (act on them; never cut the output of `agent-fleet read`):\n{}",
            lines.join("\n")
        );
        let out = json!({ "hookSpecificOutput": {
            "hookEventName": "PostToolUse", "additionalContext": text } });
        h.out = Some(out.to_string());
    }
    h
}

/// `hook unread`: one `/state` read from the hub, then the acks, then the tells, all under an
/// exclusive flock on `lock`, one file per agent. The hook wired twice (user and project
/// settings) runs twice at once; the copy that finds the lock held prints nothing, as the holder
/// hands the same tells over (#1231). The kernel drops a dead holder's flock, so a crash blocks
/// nothing. A printed tell is kept in `handed` and acked only when `transcript`, the session's,
/// shows its text (#1270); one the agent went on without is printed again, `shown::MAX_SHOWS`
/// times in all, then acked with a line for the host's log. With no transcript to read there is
/// no proof to wait for: a tell is acked as it is printed. Silent (`None`) with nothing to print,
/// the lock held, a hub that does not answer inside `HOOK_BUDGET`, or any error.
pub async fn unread_with(
    client: &crate::client::Client,
    me: &Actor,
    project: &str,
    lock: &Path,
    handed: &Path,
    transcript: &Path,
) -> Option<String> {
    use crate::shown::{self, Fate, Handed};
    let _held = crate::lock::lock_file(lock, Duration::ZERO, "another hook unread")
        .await
        .ok()?;
    let offset = shown::length(transcript);
    let mut state = tokio::time::timeout(HOOK_BUDGET, client.state())
        .await
        .ok()?
        .ok()?;
    let now = chrono::Utc::now();
    let (mut seen, mut hold, mut keep, mut lost) = (vec![], vec![], vec![], vec![]);
    // The host brings the files; the hook only names what is here, and holds the rest, so a slow
    // file keeps no other tell from the agent.
    let received = crate::files::received(handed.parent().unwrap_or(handed));
    hold.extend(crate::files::name_mail(&received, &mut state, &me.id, now));
    let mut given_up: Vec<String> = vec![];
    for h in shown::load(handed) {
        match h.fate(now) {
            Fate::Shown => seen.push(h.id),
            // Another session's transcript (`/clear`) says nothing more: the text went with it.
            Fate::Waiting if h.transcript == transcript => {
                hold.push(h.id.clone());
                keep.push(h);
            }
            _ if h.shows >= shown::MAX_SHOWS => {
                given_up.push(h.id.clone());
                seen.push(h.id);
            }
            _ => lost.push(h),
        }
    }
    let mut h = unread_output(&state, me, project, now, &seen, &hold);
    let unread: Vec<&String> = state
        .unread_for(&me.id, now)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    keep.retain(|k| unread.contains(&&k.id));
    // Not printed this time (over `MAX_TEXT`): its count stands.
    keep.extend(
        lost.iter()
            .filter(|l| unread.contains(&&l.id) && !h.printed.contains(&l.id))
            .cloned(),
    );
    given_up.retain(|id| unread.contains(&id));
    match offset {
        Some(offset) => keep.extend(h.printed.iter().map(|id| Handed {
            id: id.clone(),
            shows: 1 + lost.iter().find(|l| l.id == *id).map_or(0, |l| l.shows),
            transcript: transcript.to_path_buf(),
            offset,
            at: now,
        })),
        None => h
            .acks
            .extend(h.printed.iter().map(|id| crate::read_ack(me, project, id))),
    }
    // Before the print: a tell nobody remembers printing would be printed at every tool call.
    let saved = shown::save(handed, &keep).is_ok();
    // Spooled first: an ack the hub does not take in time replays on the next write.
    if !h.acks.is_empty() && h.acks.iter().all(|a| client.queue(a).is_ok()) {
        let _ = tokio::time::timeout(HOOK_BUDGET, client.flush_spool()).await;
    }
    if let Some(dir) = handed.parent() {
        for id in given_up {
            let (who, n) = (&me.id, shown::MAX_SHOWS);
            shown::log(
                dir,
                &format!(
                    "hook unread: {who}: tell {id} was printed {n} times and the session's transcript never showed it; marked read"
                ),
            );
        }
    }
    // Acked as printed (no transcript): never kept back.
    let tells = h.out.filter(|_| saved || offset.is_none());
    match context_advice(&state, me, handed.parent()?, transcript, now) {
        Some(advice) => Some(with_context(tells, &advice)),
        None => tells,
    }
}

/// One short advice to a Claude implementer whose context passed `CONTEXT_ADVICE_PCT`, once per
/// session (#1883). Not to a lead or the coordinator, whose sessions rotate; a Claude Code
/// subagent never gets here. `transcript` names the running session: a snapshot of another one
/// (before a `/clear`) says nothing.
fn context_advice(
    state: &State,
    me: &Actor,
    data_dir: &Path,
    transcript: &Path,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<String> {
    let snap = crate::context_snapshot::fresh_context(data_dir, &me.id, now)?;
    let pct = snap.used_pct.filter(|p| *p >= CONTEXT_ADVICE_PCT)?;
    if transcript.file_stem()?.to_str()? != snap.session || state.lead_or_root(&me.id) {
        return None;
    }
    let advised = data_dir.join("claude-context-advised.json");
    if reported(&advised, &snap.session) {
        return None;
    }
    remember(&advised, &snap.session);
    Some(format!(
        "agent-fleet advice: your context is {pct:.0}% full. Before it is compacted, commit and \
         push what you have and write down where you stand (what is done, what is next) in the \
         repository or the pull request. Then go on with your task."
    ))
}

/// The hook's output with `text` added to what it already hands the agent.
fn with_context(out: Option<String>, text: &str) -> String {
    let had = out
        .and_then(|o| serde_json::from_str::<Value>(&o).ok())
        .and_then(|v| {
            v["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .map(|t| format!("{t}\n\n"))
        })
        .unwrap_or_default();
    json!({ "hookSpecificOutput": {
        "hookEventName": "PostToolUse", "additionalContext": format!("{had}{text}") } })
    .to_string()
}

/// Beside the read cursor `said/<agent>`: there while the agent's last turn ended with nothing
/// running in the background.
pub(crate) fn still_file(data: &Path, agent: &str) -> std::path::PathBuf {
    data.join("said")
        .join(format!("{}.still", file_part(agent)))
}

/// Keeps [`still_file`] for a forced handover (#2506). `background_tasks` of a `Stop` lists
/// what is in flight, subagents and shells: empty writes the file, anything else, or a program
/// that does not say, takes it away. A new turn takes it away too: an interrupted one ends
/// with no `Stop`.
fn note_still(data: &Path, agent: &str, signal: &str, input: &Value) {
    if input.get("agent_id").is_some() || !matches!(signal, "turn_end" | "prompt") {
        return;
    }
    let file = still_file(data, agent);
    let none = input["background_tasks"]
        .as_array()
        .is_some_and(Vec::is_empty);
    if signal == "turn_end" && none {
        let _ = std::fs::create_dir_all(data.join("said"));
        let _ = std::fs::write(file, "");
    } else {
        let _ = std::fs::remove_file(file);
    }
}

/// Beside the read cursor `said/<agent>`: written when a person typed in the pane.
pub(crate) fn heard_file(cursor: &Path) -> std::path::PathBuf {
    let mut name = cursor.as_os_str().to_owned();
    name.push(".heard");
    name.into()
}

/// `name` as a file-name part: ASCII letters, digits and `-` kept, anything else `_`.
pub(crate) fn file_part(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The cache stamp of `pane`: one per pane, so one agent's empty check never silences another's.
fn unread_stamp(paths: &Paths, pane: &str) -> std::path::PathBuf {
    paths
        .dir
        .join(format!("unread.checked.{}", file_part(pane)))
}

/// The flock of `agent`'s `hook unread`: one per agent, whichever settings file ran the hook.
fn unread_lock(paths: &Paths, agent: &str) -> std::path::PathBuf {
    paths.dir.join(format!("unread.lock.{}", file_part(agent)))
}

/// Where `agent`'s tells wait that `hook unread` printed and nothing proves shown (`shown`).
pub(crate) fn handed_file(paths: &Paths, agent: &str) -> std::path::PathBuf {
    paths
        .dir
        .join(format!("unread.handed.{}", file_part(agent)))
}

/// Whether `stamp` is younger than `UNREAD_CACHE`.
fn fresh(stamp: &Path) -> bool {
    std::fs::metadata(stamp)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < UNREAD_CACHE)
}

/// The `hook unread` entry, for a `claude` agent in a herdr pane only, with the environment `var`
/// reads: outside Claude Code (`CLAUDECODE` unset) it asks nothing, not even herdr. Devin's tells
/// come by `hook mail` (both would show it twice), and a `claude` run inside another program's pane, or a
/// Claude Code subagent (its hook input carries `agent_id`), must not take the pane agent's.
pub async fn unread_hook(
    paths: &Paths,
    hub: Option<&str>,
    token_file: Option<&Path>,
    project: &str,
    host: &str,
    input: &str,
    var: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    // Outside Claude Code (a devin wired the same settings) there is no claude to read for.
    if var("CLAUDECODE").is_none_or(|v| v.is_empty()) {
        return None;
    }
    let input: Value = serde_json::from_str(input).unwrap_or_default();
    if input.get("agent_id").is_some() {
        return None;
    }
    // A tmux or Orca pane is told who it is. No tells come by this hook there: only the word of
    // a command ended for memory. The pane decides: a herdr pane may carry a
    // `AGENT_FLEET_AGENT` its server inherited from a person's shell.
    let chat = crate::seat::noted_chat();
    let herdr_pane = var("HERDR_PANE_ID").filter(|p| !p.is_empty());
    if chat.is_none()
        && herdr_pane.is_none()
        && let Some(agent) = var("AGENT_FLEET_AGENT").filter(|a| !a.is_empty())
    {
        let word = crate::limits::word(&paths.dir, &agent)?;
        let out = with_context(None, &word.text);
        word.told();
        let event = input["hook_event_name"].as_str().unwrap_or_default();
        return Some(match event {
            FAILURE_EVENT => named(&out, FAILURE_EVENT),
            _ => out,
        });
    }
    let pane = herdr_pane.or_else(|| chat.map(|_| crate::mux::SEAT_PANE.into()))?;
    let stamp = unread_stamp(paths, &pane);
    // After a failed tool call Claude Code runs this hook as `PostToolUseFailure`, and takes
    // only an answer that says so. A failure is looked at at once.
    let failed = input["hook_event_name"] == FAILURE_EVENT;
    if !failed && fresh(&stamp) {
        return None;
    }
    let (agent, program) = tokio::time::timeout(HOOK_BUDGET, who_with(host, var, Some(&paths.dir)))
        .await
        .ok()??;
    if program != "claude" {
        return None;
    }
    // Read on this machine: a hub that does not answer keeps it from nobody.
    let ended = crate::limits::word(&paths.dir, &agent);
    let me = Actor {
        kind: ActorKind::Agent,
        id: agent,
    };
    let tells = async {
        let token = cli_token(paths, token_file)?;
        let client = crate::client::Client::new(hub?, token, paths.spool());
        let lock = unread_lock(paths, &me.id);
        let handed = handed_file(paths, &me.id);
        let transcript = Path::new(input["transcript_path"].as_str().unwrap_or_default());
        unread_with(&client, &me, project, &lock, &handed, transcript).await
    };
    let mut out = tells.await;
    if out.is_none() {
        let _ = std::fs::write(&stamp, "");
    }
    if let Some(word) = ended {
        out = Some(with_context(out, &word.text));
        word.told();
    }
    match failed {
        true => out.map(|o| named(&o, FAILURE_EVENT)),
        false => out,
    }
}

const FAILURE_EVENT: &str = "PostToolUseFailure";

/// The hook's answer `out` as one of `event`.
fn named(out: &str, event: &str) -> String {
    let mut v: Value = serde_json::from_str(out).unwrap_or_default();
    v["hookSpecificOutput"]["hookEventName"] = event.into();
    v.to_string()
}

/// The statusline's own signal: `context_window.used_percentage` at CONTEXT_FULL_PCT or more,
/// once per Claude session (deduped in `file` — a session-id list next to
/// `claude-rate-limits.json`). Never fails.
pub async fn context_full(
    paths: &Paths,
    hub: Option<&str>,
    token_file: Option<&Path>,
    project: &str,
    host: &str,
    input: &Value,
) {
    let Some(pct) = input["context_window"]["used_percentage"].as_f64() else {
        return;
    };
    if pct < CONTEXT_FULL_PCT {
        return;
    }
    let Some(session) = input["session_id"].as_str() else {
        return;
    };
    let Some(file) = Paths::base()
        .ok()
        .map(|d| d.join("claude-context-full.json"))
    else {
        return;
    };
    if reported(&file, session) {
        return;
    }
    let spooled = AtomicBool::new(false);
    let _ = tokio::time::timeout(
        HOOK_BUDGET,
        emit(
            paths,
            hub,
            token_file,
            project,
            host,
            "context_full",
            Some(format!("context {:.0}% used", pct)),
            &Value::Null,
            &spooled,
        ),
    )
    .await;
    // Not written (herdr silent, no token, a spool that failed): the next statusline tries
    // again (#1225).
    if spooled.into_inner() {
        remember(&file, session);
    }
}

/// `session` was already reported in `file` (a `{"sessions": […]}` list, capped at 1000).
pub(crate) fn reported(file: &Path, session: &str) -> bool {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["sessions"].as_array().cloned())
        .is_some_and(|s| s.iter().any(|x| x.as_str() == Some(session)))
}

pub(crate) fn remember(file: &Path, session: &str) {
    let mut sessions: Vec<String> = std::fs::read_to_string(file)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| {
            v["sessions"].as_array().map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
        })
        .unwrap_or_default();
    // The list is oldest first; re-reporting a session refreshes its place, and the cap
    // always evicts the oldest, not whichever side the last write left at the front.
    sessions.retain(|s| s != session);
    sessions.push(session.to_string());
    let over = sessions.len().saturating_sub(1000);
    sessions.drain(..over);
    let body = json!({ "sessions": sessions }).to_string();
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = file.with_extension("tmp");
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, file);
    }
}

/// The signalled stops for `waiting`-style views: `question` signals are questions for the
/// principal — (agent, since, text).
pub fn questions(s: &State) -> Vec<(&str, chrono::DateTime<chrono::Utc>, &str)> {
    s.episodes
        .iter()
        .filter(|(id, _)| s.agents.contains_key(id))
        .filter_map(|(id, stop)| {
            let p = stop.program.as_ref()?;
            (p.cause == crate::state::EpisodeCause::Question).then_some((
                id.as_str(),
                p.since,
                p.detail.as_str(),
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_errors_words_are_masked_and_cut_and_keep_what_is_read_of_them() {
        let key = format!("sk-or-v1-{}", "0a1b2c3d".repeat(8));
        let id = "9f8e7d6c".repeat(8);
        let message = format!(
            "API Error: 402 This request requires more credits, or fewer max_tokens. You requested up to 128000 tokens, but can only afford 101787. The key {key} is short. To increase, visit https://openrouter.ai/workspaces/default/keys/{id} and adjust the key's weekly limit"
        );
        let failure = json!({ "hook_event_name": "StopFailure", "error": "unknown",
            "error_details": "x ".repeat(2000), "last_assistant_message": message });
        let got = map(&failure).unwrap().1.unwrap();
        for kept in [
            "API Error: 402",
            "up to 128000 tokens, but can only afford 101787",
            "visit https://openrouter.ai/workspaces/default/keys and adjust the key's weekly limit",
        ] {
            assert!(got.contains(kept), "{kept}: {got}");
        }
        assert!(!got.contains(&key) && !got.contains(&id), "{got}");
        assert!(got.len() < 1000, "{}", got.len());
        let mixed = "https://example.test/keys/Ab3dEf6hIj9kLm2nOp5q";
        assert_eq!(error_line(mixed, 100), "https://example.test/keys");
    }

    #[test]
    fn a_permission_request_names_its_tool() {
        let v = json!({ "hook_event_name": "PermissionRequest", "tool_name": "Bash" });
        let got = map(&v);
        assert_eq!(got, Some(("asked".to_string(), Some("Bash".to_string()))));
        assert_eq!(
            map(&json!({ "hook_event_name": "PermissionRequest" })),
            None
        );
    }

    #[tokio::test]
    async fn words_sent_before_a_command_go_once_and_said_again_they_go_again() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            dir: dir.path().into(),
        };
        let transcript = dir.path().join("t.jsonl");
        let named = transcript.to_str().unwrap();
        std::fs::create_dir_all(dir.path().join("said")).unwrap();
        std::fs::write(transcript_file(&paths, "agent:h/s/a"), named).unwrap();
        // No hub answers: each write is spooled.
        let client = crate::client::Client::new("http://127.0.0.1:1", String::new(), paths.spool());
        let mut log = String::new();
        let mut typed = |text: &str| {
            log.push_str(&crate::typed::tests::prompt(text));
            std::fs::write(&transcript, &log).unwrap();
        };
        let command = async || keep_typed_now(&paths, "p", "agent:h/s/a", "claude", &client).await;
        let spooled = || -> Vec<String> {
            let lines = std::fs::read_to_string(paths.spool()).unwrap_or_default();
            (lines.lines())
                .map(|l| serde_json::from_str::<Value>(l).unwrap())
                .map(|e| e["data"]["text"].as_str().unwrap().to_string())
                .collect()
        };
        let turn_end = |fleet: bool| {
            let input = json!({ "transcript_path": named, "last_assistant_message": "Ended." });
            queue_said(&paths, "p", "agent:h/s/a", "claude", &input, |k| match k {
                "HERDR_ENV" => Some("1".into()),
                "AGENT_FLEET_PROJECT" => fleet.then(|| "p".into()),
                _ => None,
            });
        };
        // A pane the turn's end keeps nothing of: the same words in two turns.
        typed("close the goal");
        command().await.unwrap();
        command().await.unwrap();
        turn_end(false);
        typed("close the goal");
        command().await.unwrap();
        assert_eq!(spooled(), ["close the goal", "close the goal"]);
        // Typed twice within one turn, between two commands.
        typed("close the goal");
        command().await.unwrap();
        assert_eq!(spooled().len(), 3);
        // A kept pane: the turn's end sends the reply once, and no line a command sent.
        turn_end(true);
        turn_end(true);
        assert_eq!(spooled()[3..], ["Ended."]);
    }

    /// #3306: a line is kept under the moment it was typed, however late it is sent; the reply
    /// under the moment it is kept.
    #[test]
    fn a_typed_line_sent_late_keeps_the_time_it_was_typed() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            dir: dir.path().into(),
        };
        let transcript = dir.path().join("t.jsonl");
        let mut line: Value =
            serde_json::from_str(&crate::typed::tests::prompt("close the goal")).unwrap();
        line["timestamp"] = "2026-12-30T10:00:00.250Z".into();
        std::fs::write(&transcript, format!("{line}\n")).unwrap();
        let input = json!({ "transcript_path": transcript, "last_assistant_message": "Ended." });
        let before = chrono::Utc::now();
        queue_said(&paths, "p", "agent:h/s/a", "claude", &input, |k| match k {
            "HERDR_ENV" => Some("1".into()),
            "AGENT_FLEET_PROJECT" => Some("p".into()),
            _ => None,
        });
        let spooled = std::fs::read_to_string(paths.spool()).unwrap();
        let kept: Vec<Envelope<Known>> = (spooled.lines())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let typed: chrono::DateTime<chrono::Utc> = "2026-12-30T10:00:00.250Z".parse().unwrap();
        let id = ulid::Ulid::from_string(&kept[0].id).unwrap();
        assert_eq!(kept[0].ts, typed);
        assert_eq!(id.timestamp_ms(), typed.timestamp_millis() as u64);
        assert!(kept[1].ts >= before, "the reply is of now");
    }

    #[test]
    fn a_turns_typed_words_and_reply_are_spooled_masked_for_a_fleet_pane_only() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            dir: dir.path().into(),
        };
        let transcript = dir.path().join("t.jsonl");
        let typed = crate::typed::tests::prompt("use password=hunter2 there");
        std::fs::write(&transcript, typed).unwrap();
        let input = json!({ "hook_event_name": "Stop", "transcript_path": transcript,
            "last_assistant_message": "Done, TOKEN=abc123 is set." });
        let spooled = || std::fs::read_to_string(paths.spool()).unwrap_or_default();
        let run = |program: &str, fleet: bool, input: &Value| {
            queue_said(&paths, "p", "agent:h/s/a", program, input, |k| match k {
                "HERDR_ENV" => Some("1".into()),
                "AGENT_FLEET_PROJECT" => fleet.then(|| "p".into()),
                _ => None,
            });
        };
        let mut sub = input.clone();
        sub["agent_id"] = "x".into();
        run("claude", false, &input);
        run("codex", true, &input);
        run("claude", true, &sub);
        assert_eq!(spooled(), "");
        run("claude", true, &input);
        let lines = spooled();
        assert!(
            !lines.contains("hunter2") && !lines.contains("abc123"),
            "{lines}"
        );
        let said: Vec<(String, String)> = lines
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .map(|e| {
                assert_eq!(e["type"], "said.kept");
                let of = |k: &str| e["data"][k].as_str().unwrap().to_string();
                (of("speaker"), of("text"))
            })
            .collect();
        assert_eq!(
            said,
            [
                ("person".into(), "use password=[masked] there".into()),
                ("agent".into(), "Done, TOKEN=[masked] is set.".into()),
            ]
        );
        // The turn is read once.
        run("claude", true, &input);
        assert_eq!(spooled(), lines);
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(paths.spool()).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o600);
    }

    fn sig(input: Value) -> Option<String> {
        map(&input).map(|(s, _)| s)
    }

    #[test]
    fn the_hook_map_covers_every_documented_event() {
        let m = |name: &str, extra: Value| {
            let mut v = json!({ "hook_event_name": name });
            v.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            sig(v)
        };
        // StopFailure: the error kind picks the signal
        let sf = |error: &str| {
            m(
                "StopFailure",
                json!({ "error": error, "error_details": "d", "last_assistant_message": "l1\nl2" }),
            )
        };
        assert_eq!(sf("rate_limit").as_deref(), Some("rate_limit"));
        for e in [
            "billing_error",
            "account_on_hold",
            "authentication_failed",
            "oauth_org_not_allowed",
        ] {
            assert_eq!(sf(e).as_deref(), Some("account"), "{e}");
        }
        for e in ["overloaded", "server_error", "whatever_new"] {
            assert_eq!(sf(e).as_deref(), Some("error"), "{e}");
        }
        // detail = error_details + first line of last_assistant_message
        let v = json!({ "hook_event_name": "StopFailure", "error": "overloaded",
            "error_details": "HTTP 529", "last_assistant_message": "was writing\nrest" });
        let (_, d) = map(&v).unwrap();
        assert_eq!(d.as_deref(), Some("HTTP 529: was writing"));
        // Notification types
        let n = |t: &str| {
            m(
                "Notification",
                json!({ "notification_type": t, "message": "m" }),
            )
        };
        assert_eq!(n("permission_prompt").as_deref(), Some("permission"));
        assert_eq!(n("idle_prompt").as_deref(), Some("idle"));
        for t in [
            "agent_needs_input",
            "elicitation_dialog",
            "elicitation_url_dialog",
        ] {
            assert_eq!(n(t).as_deref(), Some("question"), "{t}");
        }
        assert_eq!(n("quota_auto_resume_stale").as_deref(), Some("quota"));
        assert_eq!(n("quota_auto_resume_disabled").as_deref(), Some("quota"));
        assert_eq!(n("quota_auto_resume_fired").as_deref(), Some("resumed"));
        assert_eq!(n("unrelated"), None);
        // question carries the message as detail
        let v = json!({ "hook_event_name": "Notification",
            "notification_type": "elicitation_dialog", "message": "which one?" });
        assert_eq!(map(&v).unwrap().1.as_deref(), Some("which one?"));
        // PreCompact only when automatic; the episode boundaries
        assert_eq!(
            m("PreCompact", json!({ "trigger": "auto" })).as_deref(),
            Some("compacting")
        );
        // #811: a manual compaction and a new session reset what was typed before
        assert_eq!(
            m("PreCompact", json!({ "trigger": "manual" })).as_deref(),
            Some("context_reset")
        );
        assert_eq!(
            m("SessionStart", json!({})).as_deref(),
            Some("context_reset")
        );
        // #651: the completed compaction, by devin's name and Claude Code's
        for event in ["PostCompaction", "PostCompact"] {
            assert_eq!(m(event, json!({})).as_deref(), Some("compacted"), "{event}");
            assert_eq!(m(event, json!({ "trigger": "manual" })), None, "{event}");
        }
        assert_eq!(m("Stop", json!({})).as_deref(), Some("turn_end"));
        assert_eq!(
            m("UserPromptSubmit", json!({ "prompt": "hi" })).as_deref(),
            Some("prompt")
        );
        // unknown events report nothing; garbage input is no event
        assert_eq!(m("SessionEnd", json!({})), None);
        assert!(
            serde_json::from_str::<Value>("not json")
                .ok()
                .and_then(|v| map(&v))
                .is_none()
        );
    }

    #[tokio::test]
    async fn outside_herdr_the_hook_is_silent() {
        // No HERDR_* env (a plain shell, a CI run): no agent to name, no write — exit 0.
        unsafe { std::env::remove_var("HERDR_ENV") };
        assert!(who("h").await.is_none());
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            dir: dir.path().to_path_buf(),
        };
        hook(
            &paths,
            None,
            None,
            "p",
            "h",
            r#"{"hook_event_name":"Stop"}"#,
        )
        .await;
    }

    #[test]
    fn reported_sessions_dedupe() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("cf.json");
        assert!(!reported(&f, "s1"));
        remember(&f, "s1");
        assert!(reported(&f, "s1"));
        assert!(!reported(&f, "s2"));
    }

    #[test]
    fn the_session_cap_evicts_oldest_first() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("cf.json");
        for i in 0..1005 {
            remember(&f, &format!("s{i}"));
        }
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        let sessions: Vec<&str> = v["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s.as_str())
            .collect();
        assert_eq!(sessions.len(), 1000);
        assert_eq!(sessions[0], "s5", "the five oldest are evicted");
        assert_eq!(sessions[999], "s1004");
        // A re-reported session refreshes its place instead of duplicating.
        remember(&f, "s5");
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        let sessions: Vec<&str> = v["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s.as_str())
            .collect();
        assert_eq!(sessions.len(), 1000);
        assert_eq!(sessions[999], "s5");
    }

    #[tokio::test]
    async fn a_hung_hub_still_keeps_the_signal() {
        // A hub that accepts and never answers: the write budget ends, but the event was
        // spooled first — a timeout never loses a signal.
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            dir: dir.path().to_path_buf(),
        };
        let hang = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hub = format!("http://{}", hang.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((s, _)) = hang.accept().await {
                std::mem::forget(s);
            }
        });
        let spooled = AtomicBool::new(false);
        let timed_out = tokio::time::timeout(
            Duration::from_millis(300),
            send(
                &paths,
                hub.as_str(),
                "tok".into(),
                "p",
                "agent:h/s/a".into(),
                "claude".into(),
                "turn_end",
                None,
                &spooled,
            ),
        )
        .await;
        assert!(timed_out.is_err(), "the flush hangs past the budget");
        assert!(spooled.load(Ordering::Relaxed));
        let spooled = std::fs::read_to_string(paths.spool()).unwrap();
        assert!(
            spooled.contains("agent.signal") && spooled.contains("agent:h/s/a"),
            "the signal is spooled, not lost: {spooled}"
        );
    }

    /// #1225: a signal that never reached the disk is not one to remember as sent.
    #[tokio::test]
    async fn a_signal_that_could_not_be_spooled_is_not_marked_written() {
        let dir = tempfile::tempdir().unwrap();
        let not_a_dir = dir.path().join("file");
        std::fs::write(&not_a_dir, "").unwrap();
        let paths = Paths { dir: not_a_dir };
        let spooled = AtomicBool::new(false);
        send(
            &paths,
            "http://127.0.0.1:1",
            "tok".into(),
            "p",
            "agent:h/s/a".into(),
            "claude".into(),
            "context_full",
            None,
            &spooled,
        )
        .await;
        assert!(!spooled.load(Ordering::Relaxed));
    }

    #[test]
    fn a_typed_prompt_is_reminded_of_the_open_cards_of_its_agent_only() {
        let mut s = State::default();
        let actor = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/lead".into(),
        };
        let card = json!({ "question": "may I send it?" });
        let raised = Known::AskRaised(serde_json::from_value(card).unwrap());
        let e = Envelope::new(actor, "p", raised);
        let id = e.id.clone();
        s.apply(&e.into_event());
        let text = open_cards(&s, "agent:h/s/lead").unwrap();
        assert!(
            text.contains(&id) && text.contains("ask withdraw"),
            "{text}"
        );
        assert_eq!(open_cards(&s, "agent:h/s/other"), None);
    }

    // ---- hook unread ----

    fn tell_to_b(text: &str) -> (Actor, Actor, Vec<Envelope<Known>>) {
        let a = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/a".into(),
        };
        let b = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/b".into(),
        };
        let e = Envelope::new(
            a.clone(),
            "p",
            Known::MsgSent(MsgSent {
                to: b.id.clone(),
                kind: "DECIDE".into(),
                reference: "r#1".into(),
                text: text.into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        (a, b, vec![e])
    }

    fn fold(es: &[Envelope<Known>]) -> State {
        let mut s = State::default();
        for e in es {
            s.apply(&e.clone().into_event());
        }
        s
    }

    #[test]
    fn an_answer_after_a_failed_call_names_that_event_and_keeps_its_text() {
        let out = with_context(None, "word");
        let v: Value = serde_json::from_str(&named(&out, FAILURE_EVENT)).unwrap();
        assert_eq!(
            v["hookSpecificOutput"]["hookEventName"],
            "PostToolUseFailure"
        );
        assert_eq!(v["hookSpecificOutput"]["additionalContext"], "word");
    }

    #[test]
    fn unread_output_is_post_tool_use_additional_context_with_the_acks() {
        let (_, b, es) = tell_to_b("push gated: wait for review");
        let s = fold(&es);
        let h = unread_output(&s, &b, "p", chrono::Utc::now(), &[], &[]);
        let out = h.out.unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["hookSpecificOutput"]["hookEventName"], "PostToolUse");
        let text = v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(
            text.contains("DECIDE") && text.contains("push gated: wait for review"),
            "{text}"
        );
        // Printed is not read (#1270).
        assert!(h.acks.is_empty());
        let id = es[0].id.clone();
        assert_eq!(h.printed, std::slice::from_ref(&id));
        // In the session's transcript it is: acked, not printed again.
        let h = unread_output(
            &s,
            &b,
            "p",
            chrono::Utc::now(),
            std::slice::from_ref(&id),
            &[],
        );
        assert!(h.out.is_none() && h.printed.is_empty());
        assert_eq!(h.acks.len(), 1);
        assert_eq!(h.acks[0].re.as_deref(), Some(id.as_str()));
        assert_eq!(h.acks[0].actor.id, b.id);
        // Neither yet: silent, and still unread.
        let h = unread_output(&s, &b, "p", chrono::Utc::now(), &[], &[id]);
        assert!(h.out.is_none() && h.acks.is_empty() && h.printed.is_empty());
    }

    /// Text over the harness's cut would lose tells: the rest waits for the next tool call.
    #[test]
    fn unread_output_stays_under_the_harness_cut_and_always_has_a_tell() {
        let long = "x".repeat(MAX_TEXT / 2 - 200);
        let (mut es, mut ids) = (Vec::new(), Vec::new());
        for text in [&long, &long, &long, &"y".repeat(2 * MAX_TEXT)] {
            let (_, _, e) = tell_to_b(text);
            ids.push(e[0].id.clone());
            es.extend(e);
        }
        let (_, b, _) = tell_to_b("");
        ids.sort();
        let s = fold(&es);
        let printed = |hold: &[String]| {
            let h = unread_output(&s, &b, "p", chrono::Utc::now(), &[], hold);
            (h.printed, h.out.unwrap().len())
        };
        let (first, size) = printed(&[]);
        assert!(!first.is_empty() && first.len() < 4 && size < 2 * MAX_TEXT + 1_000);
        let huge = es.last().unwrap().id.clone();
        let others: Vec<String> = ids.iter().filter(|i| **i != huge).cloned().collect();
        // Several tells: under the harness's cut of about 10 KB, header and all.
        let (several, size) = printed(std::slice::from_ref(&huge));
        assert!(several.len() == 2 && size < 9_000, "{several:?} {size}");
        assert_eq!(printed(&others).0, [huge], "alone, however long");
    }

    #[test]
    fn unread_output_acks_a_taken_tell_without_printing_it() {
        let (_, b, mut es) = tell_to_b("do the secret thing");
        let sent = es[0].id.clone();
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        es.push(
            Envelope::new(
                host,
                "p",
                Known::MsgDelivered(crate::event::MsgDelivered {
                    to: b.id.clone(),
                    observed: crate::event::AgentState::Working,
                    rung: None,
                    attempts: Some(1),
                    ack: true,
                    session: None,
                    taken: true,
                }),
            )
            .re(&sent),
        );
        let s = fold(&es);
        assert!(s.taken(&sent, &b.id), "the fold records it");
        assert!(
            !s.taken(&sent, "agent:h/s/other"),
            "only for the agent rung"
        );
        let h = unread_output(&s, &b, "p", chrono::Utc::now(), &[], &[]);
        let out = h.out.unwrap();
        assert!(!out.contains("do the secret thing"), "{out}");
        assert!(out.contains(&sent), "{out}");
        assert_eq!(h.acks.len(), 1, "still acked");
        assert!(h.printed.is_empty());
    }

    #[test]
    fn a_msg_delivered_without_taken_reads_untaken_and_writes_no_field() {
        let d: crate::event::MsgDelivered =
            serde_json::from_str(r#"{"to":"agent:h/s/b","observed":"working","ack":true}"#)
                .unwrap();
        assert!(!d.taken);
        assert!(!serde_json::to_string(&d).unwrap().contains("taken"));
    }

    /// The tell to `b`, a ring of it with `taken` typed at `rung`, and `before` events between.
    fn rung_with(rung_offset_s: i64, up_age_s: i64, before: Vec<Known>) -> (State, Actor, String) {
        let (_, b, mut es) = tell_to_b("secret");
        let sent = es[0].id.clone();
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        for k in before {
            let who = match k {
                Known::AgentUp(_) => host.clone(),
                _ => b.clone(),
            };
            let mut e = Envelope::new(who, "p", k);
            // An `agent.up` is numbered by its id: this one came up `up_age_s` ago.
            if matches!(e.body, Known::AgentUp(_)) {
                let at = chrono::Utc::now() - chrono::Duration::seconds(up_age_s);
                e.id = ulid::Ulid::from_datetime(at.into()).to_string();
            }
            es.push(e);
        }
        es.push(
            Envelope::new(
                host,
                "p",
                Known::MsgDelivered(crate::event::MsgDelivered {
                    to: b.id.clone(),
                    observed: crate::event::AgentState::Working,
                    rung: Some(chrono::Utc::now() + chrono::Duration::seconds(rung_offset_s)),
                    attempts: Some(1),
                    ack: true,
                    session: None,
                    taken: true,
                }),
            )
            .re(&sent),
        );
        (fold(&es), b, sent)
    }

    fn signal(b: &Actor, name: &str) -> Known {
        Known::AgentSignal(crate::event::AgentSignal {
            agent: b.id.clone(),
            program: "claude".into(),
            signal: name.into(),
            detail: None,
        })
    }

    #[test]
    fn a_taken_ring_is_not_kept_when_a_reset_or_a_new_program_came_after_it() {
        let b = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/b".into(),
        };
        let up = Known::AgentUp(crate::event::AgentUp {
            agent: b.id.clone(),
            host: "h".into(),
            kind: Some("claude".into()),
            state: crate::event::AgentState::Working,
            pane: None,
        });
        // Up 20 s ago, rung 10 s ago; the signal (logged now) came before the late
        // `msg.delivered`: only the compaction or reset guard can refuse it.
        for (what, signal_name) in [
            ("auto compaction", "compacting"),
            ("manual compact or new session", "context_reset"),
        ] {
            let (s, b, sent) = rung_with(-10, 20, vec![up.clone(), signal(&b, signal_name)]);
            assert!(!s.taken(&sent, &b.id), "{what}");
            // Control: the same events with the ring typed after the signal hold.
            let (s, b, sent) = rung_with(10, 20, vec![up.clone(), signal(&b, signal_name)]);
            assert!(s.taken(&sent, &b.id), "{what}: ring after it");
        }
        // A program that came up (now) after the ring (10 s ago): the life guard.
        let (s, b, sent) = rung_with(-10, 0, vec![up.clone()]);
        assert!(!s.taken(&sent, &b.id), "a program that came up after it");
        // Control: up 20 s ago, nothing since.
        let (s, b, sent) = rung_with(-10, 20, vec![up]);
        assert!(s.taken(&sent, &b.id));
    }

    /// #2160: the tell that started a turn is read when the turn ends without a tool call.
    #[test]
    fn a_turn_that_ends_reads_the_tell_that_started_it_and_no_queued_one() {
        use crate::shown::tests::{assistant, queued, user};
        let (_, b, mut es) = tell_to_b("do it");
        let taken = es[0].id.clone();
        let other = tell_to_b("and this").2.remove(0);
        let waiting = other.id.clone();
        es.push(other);
        let bell = |id: &str| format!("[fleet a→b] GO r#1: do it (ack {id})");
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            dir: dir.path().to_path_buf(),
        };
        let transcript = dir.path().join("t.jsonl");
        let text =
            user(json!(bell(&taken)), json!({})) + &queued(&bell(&waiting)) + &assistant("ok");
        std::fs::write(&transcript, text).unwrap();
        let spool = || std::fs::read_to_string(paths.spool()).unwrap_or_default();

        queue_turn_read(&paths, "p", &b.id, "codex", &transcript);
        assert!(spool().is_empty(), "no proof of how its turn ended");
        queue_turn_read(&paths, "p", &b.id, "claude", &transcript);
        let written = spool();
        assert_eq!(written.matches("msg.read").count(), 1, "{written}");
        assert!(
            written.contains(&taken) && !written.contains(&waiting),
            "{written}"
        );

        es.push(crate::read_ack(&b, "p", &taken));
        let s = fold(&es);
        let unread: Vec<&String> = s
            .unread_for(&b.id, chrono::Utc::now())
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(unread, [&waiting], "neither counted nor rung again");
    }

    #[test]
    fn a_prompt_signal_carries_only_a_doorbells_event_id() {
        let d = |p: &str| {
            map(&json!({ "hook_event_name": "UserPromptSubmit", "prompt": p }))
                .unwrap()
                .1
        };
        assert_eq!(
            d("[agent-fleet a→b] DECIDE r#1: do it (event 01ABC; ack: agent-fleet read)")
                .as_deref(),
            Some("01ABC")
        );
        assert_eq!(
            d("[fleet a→b] DECIDE r#1: do it (ack 01ABC)").as_deref(),
            Some("01ABC")
        );
        assert_eq!(d("my own secret prompt (event 01ABC)"), None);
    }

    #[test]
    fn unread_output_is_none_without_tells_for_that_agent() {
        let (a, _, es) = tell_to_b("x");
        // the sender has nothing unread either
        for s in [State::default(), fold(&es)] {
            let h = unread_output(&s, &a, "p", chrono::Utc::now(), &[], &[]);
            assert!(h.out.is_none() && h.acks.is_empty());
        }
    }

    #[test]
    fn the_unread_cache_is_per_pane_and_expires() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            dir: dir.path().to_path_buf(),
        };
        let (a, b) = (unread_stamp(&paths, "w1:p1"), unread_stamp(&paths, "w1:p2"));
        assert_ne!(a, b);
        assert!(!fresh(&a), "never checked");
        std::fs::write(&a, "").unwrap();
        assert!(
            fresh(&a) && !fresh(&b),
            "one pane's check leaves the other's due"
        );
        let old = std::time::SystemTime::now() - Duration::from_secs(30);
        std::fs::File::options()
            .write(true)
            .open(&a)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(!fresh(&a), "expired");
    }

    #[tokio::test]
    async fn a_herdr_pane_is_asked_of_herdr_whatever_agent_fleet_agent_says() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            dir: dir.path().into(),
        };
        let sock = dir.path().join("herdr.sock").to_string_lossy().into_owned();
        let herdr = tokio::net::UnixListener::bind(&sock).unwrap();
        let env = |pane: &'static str| {
            let sock = sock.clone();
            move |k: &str| match k {
                "CLAUDECODE" | "HERDR_ENV" => Some("1".into()),
                "HERDR_PANE_ID" => Some(pane.into()),
                "HERDR_SOCKET_PATH" => Some(sock.clone()),
                "AGENT_FLEET_AGENT" => Some("agent:h/s/a-person".into()),
                _ => None,
            }
        };
        let asked = || tokio::time::timeout(Duration::from_millis(200), herdr.accept());
        let (_, got) = tokio::join!(
            unread_hook(&paths, None, None, "p", "h", "{}", env("w:1")),
            asked()
        );
        assert!(got.is_ok(), "a herdr pane was not asked of herdr");
        // With no pane the word alone: nothing to say here, and herdr is left alone.
        let out = unread_hook(&paths, None, None, "p", "h", "{}", env("")).await;
        assert!(out.is_none() && asked().await.is_err());
    }

    #[tokio::test]
    async fn a_default_session_pane_still_asks_herdr_who_it_is() {
        // herdr sets no HERDR_SESSION in its default session (#146).
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("herdr.sock").to_string_lossy().into_owned();
        let herdr = tokio::net::UnixListener::bind(&sock).unwrap();
        let env = move |k: &str| match k {
            "HERDR_ENV" => Some("1".into()),
            "HERDR_PANE_ID" => Some("w:1".into()),
            "HERDR_SOCKET_PATH" => Some(sock.clone()),
            _ => None,
        };
        let task = tokio::spawn(async move { who_with("h", env, None).await });
        let asked = tokio::time::timeout(Duration::from_secs(2), herdr.accept()).await;
        assert!(
            asked.is_ok(),
            "who never reached herdr without HERDR_SESSION"
        );
        task.abort();
    }

    #[tokio::test]
    async fn a_hook_outside_claude_code_never_asks_herdr() {
        // A devin wires `hook unread` too (#583): it must cost no herdr call per tool (#593).
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            dir: dir.path().to_path_buf(),
        };
        let sock = dir.path().join("herdr.sock").to_string_lossy().into_owned();
        let herdr = tokio::net::UnixListener::bind(&sock).unwrap();
        let env = |claude: bool| {
            let sock = sock.clone();
            move |k: &str| match k {
                "HERDR_ENV" => Some("1".into()),
                "CLAUDECODE" if claude => Some("1".into()),
                "HERDR_PANE_ID" => Some("w:1".into()),
                "HERDR_SESSION" => Some("s".into()),
                "HERDR_SOCKET_PATH" => Some(sock.clone()),
                _ => None,
            }
        };
        let asked = || tokio::time::timeout(Duration::from_millis(200), herdr.accept());
        assert!(
            unread_hook(&paths, None, None, "p", "h", "{}", env(false))
                .await
                .is_none()
        );
        assert!(asked().await.is_err(), "a devin's tool call asked herdr");
        // A Claude Code subagent (its input has `agent_id`) never takes the pane agent's tells.
        let sub = r#"{"hook_event_name":"PostToolUse","agent_id":"sub1"}"#;
        assert!(
            unread_hook(&paths, None, None, "p", "h", sub, env(true))
                .await
                .is_none()
        );
        assert!(asked().await.is_err(), "a subagent's tool call asked herdr");
        // Under Claude Code it does ask: the seam reaches herdr.
        let (_, got) = tokio::join!(
            unread_hook(&paths, None, None, "p", "h", "{}", env(true)),
            asked()
        );
        assert!(got.is_ok(), "a claude's tool call never asked herdr");
    }

    /// #1883: one advice a session, past the threshold, for a worker only.
    #[test]
    fn an_implementer_is_advised_once_a_session_as_its_context_fills() {
        let dir = tempfile::tempdir().unwrap();
        let me = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/a".into(),
        };
        let status = |session: &str, pct: Option<f64>| {
            let mut window = json!({ "current_usage": { "input_tokens": 10 } });
            if let Some(pct) = pct {
                window["used_percentage"] = pct.into();
            }
            let input = json!({ "session_id": session, "context_window": window });
            crate::context_snapshot::store_context(dir.path(), &me.id, &input);
        };
        let state = State::default();
        let advice = |s: &State, session: &str| {
            let t = dir.path().join(format!("{session}.jsonl"));
            context_advice(s, &me, dir.path(), &t, chrono::Utc::now())
        };
        assert_eq!(advice(&state, "one"), None, "no snapshot");
        status("one", None);
        assert_eq!(advice(&state, "one"), None, "no percentage");
        status("one", Some(74.0));
        assert_eq!(advice(&state, "one"), None);
        status("one", Some(76.0));
        assert_eq!(advice(&state, "two"), None, "another session's snapshot");

        let mut lead = State::default();
        lead.roles.insert(
            me.id.clone(),
            crate::state::Role {
                level: crate::event::Level::DomainLead,
                lead: None,
                domain: None,
                by: "x".into(),
                since: chrono::Utc::now(),
            },
        );
        assert_eq!(advice(&lead, "one"), None);

        let got = advice(&state, "one").expect("advised");
        assert!(got.contains("76% full"), "{got}");
        assert_eq!(advice(&state, "one"), None, "once");
        status("two", Some(80.0));
        assert!(advice(&state, "two").is_some(), "a new session");

        std::fs::write(
            crate::context_snapshot::context_file(dir.path(), &me.id),
            "{broken",
        )
        .unwrap();
        assert_eq!(advice(&state, "three"), None);

        assert_eq!(added(&with_context(None, "x")), "x");
        let tells = with_context(None, "tells");
        assert_eq!(added(&with_context(Some(tells), "x")), "tells\n\nx");
    }

    fn client(base: &str, dir: &Path) -> crate::client::Client {
        crate::client::Client::new(base, "tok".into(), dir.join("spool"))
    }

    /// Adds `text` to the transcript of the session in `dir`.
    fn transcript(dir: &Path, text: &str) {
        use std::io::Write;
        std::fs::File::options()
            .create(true)
            .append(true)
            .open(dir.join("t.jsonl"))
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    /// `hook unread` of `b` at a tool call of the session in `dir`.
    async fn unread(c: &crate::client::Client, b: &Actor, dir: &Path) -> Option<String> {
        transcript(dir, "");
        let at = |name: &str| dir.join(name);
        unread_with(c, b, "p", &at("lock"), &at("handed"), &at("t.jsonl")).await
    }

    /// The `additionalContext` of a hook's output.
    fn added(out: &str) -> String {
        let v: Value = serde_json::from_str(out).unwrap();
        v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .to_string()
    }

    async fn is_read(c: &crate::client::Client, b: &Actor) -> bool {
        let s = c.state().await.unwrap();
        s.unread_for(&b.id, chrono::Utc::now()).is_empty()
    }

    #[tokio::test]
    async fn unread_with_a_dead_hub_is_silent_and_fast() {
        let dir = tempfile::tempdir().unwrap();
        let (_, b, _) = tell_to_b("x");
        let t = std::time::Instant::now();
        let out = unread(&client("http://127.0.0.1:1", dir.path()), &b, dir.path()).await;
        assert!(out.is_none());
        assert!(
            t.elapsed() < Duration::from_millis(500),
            "{:?}",
            t.elapsed()
        );
    }

    /// A command waits a minute for a slow hub (`Ctx::snapshot_state`); this hook runs at every
    /// tool call of every agent and must not.
    #[tokio::test]
    async fn unread_with_a_hub_that_never_answers_ends_in_its_budget_and_marks_nothing() {
        let dir = tempfile::tempdir().unwrap();
        // Takes the connection (the backlog does) and never answers.
        let slow = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", slow.local_addr().unwrap());
        let (_, b, _) = tell_to_b("x");
        let t = std::time::Instant::now();
        let out = unread(&client(&base, dir.path()), &b, dir.path()).await;
        let took = t.elapsed();
        assert!(out.is_none());
        assert!(took < HOOK_BUDGET + Duration::from_secs(2), "{took:?}");
        assert!(!dir.path().join("spool").exists(), "nothing marked read");
        assert!(!dir.path().join("handed").exists(), "nothing shown");
    }

    /// A live hub on a free port that knows `b` and holds one tell to it, and a client of it.
    async fn hub_with_a_tell(dir: &Path, text: &str) -> (crate::client::Client, Actor) {
        let hub = crate::hub::Hub::new(crate::store::Store::memory().unwrap()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::hub::router(hub, "tok".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let c = client(&base, dir);
        let (_, b, es) = tell_to_b(text);
        // The hub takes a tell only to an agent it knows (#456).
        let up = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::AgentUp(crate::event::AgentUp {
                agent: b.id.clone(),
                host: "h".into(),
                kind: None,
                state: crate::event::AgentState::Idle,
                pane: None,
            }),
        );
        c.write(&up).await.unwrap();
        c.write(&es[0]).await.unwrap();
        (c, b)
    }

    /// #1713: a file still on its way holds its own tell and no other.
    #[tokio::test]
    async fn a_tell_whose_file_has_not_come_hides_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let file = crate::files::new_name("png");
        let text = format!("LOOK {}", crate::files::marker("shot", &file));
        let (c, b) = hub_with_a_tell(dir.path(), &text).await;
        let (_, _, es) = tell_to_b("the other one");
        c.write(&es[0]).await.unwrap();
        let out = unread(&c, &b, dir.path()).await.expect("the other tell");
        assert!(
            out.contains("the other one") && !out.contains("LOOK"),
            "{out}"
        );
        // Once the host has brought it, it is printed with its path.
        let received = crate::files::received(dir.path());
        let path = crate::files::write_private(&received, &file, b"x").unwrap();
        let out = unread(&c, &b, dir.path()).await.expect("the held tell");
        assert!(out.contains(path.to_str().unwrap()), "{out}");
    }

    #[tokio::test]
    async fn a_tell_the_session_shows_is_read_at_the_next_call_and_printed_once() {
        use crate::shown::tests::{assistant, context};
        let dir = tempfile::tempdir().unwrap();
        let (c, b) = hub_with_a_tell(dir.path(), "gate: DECIDE").await;
        let out = unread(&c, &b, dir.path()).await.expect("the tell");
        assert!(out.contains("gate: DECIDE"));
        assert!(!is_read(&c, &b).await, "printed is not read");
        // Another call of the same turn ends before the session has the text: silent, unread.
        assert_eq!(unread(&c, &b, dir.path()).await, None);
        assert!(!is_read(&c, &b).await);
        transcript(dir.path(), &(context(&added(&out)) + &assistant("on it")));
        assert_eq!(unread(&c, &b, dir.path()).await, None);
        // The ack must have reached the hub, not stalled in the spool.
        let spool = std::fs::read_to_string(dir.path().join("spool")).unwrap_or_default();
        assert!(spool.trim().is_empty(), "ack not flushed: {spool:?}");
        assert!(is_read(&c, &b).await);
        assert!(!dir.path().join("handed").exists());
        assert_eq!(unread(&c, &b, dir.path()).await, None, "shown once");
    }

    /// #1270: the harness moved the call to the background and dropped the hook's text, so the
    /// tell stays unread and the next call shows it.
    #[tokio::test]
    async fn a_tell_the_session_never_shows_stays_unread_and_is_printed_again() {
        use crate::shown::tests::{assistant, context, ran};
        let dir = tempfile::tempdir().unwrap();
        let (c, b) = hub_with_a_tell(dir.path(), "gate: DECIDE").await;
        let first = unread(&c, &b, dir.path()).await.expect("the tell");
        transcript(dir.path(), &(ran(&first) + &assistant("moved on")));
        assert!(!is_read(&c, &b).await);
        let again = unread(&c, &b, dir.path()).await.expect("the tell again");
        assert_eq!(again, first);
        // This time it arrives.
        transcript(dir.path(), &context(&added(&again)));
        assert_eq!(unread(&c, &b, dir.path()).await, None);
        assert!(is_read(&c, &b).await);
    }

    /// Printed `MAX_SHOWS` times in all, then read, with one line for the host's log.
    #[tokio::test]
    async fn a_tell_never_shown_is_read_after_the_last_print_and_logged() {
        use crate::shown::tests::assistant;
        let dir = tempfile::tempdir().unwrap();
        let (c, b) = hub_with_a_tell(dir.path(), "gate: DECIDE").await;
        let mut printed = 0;
        for _ in 0..6 {
            printed += u32::from(unread(&c, &b, dir.path()).await.is_some());
            transcript(dir.path(), &assistant("moved on"));
        }
        assert_eq!(printed, crate::shown::MAX_SHOWS);
        assert!(is_read(&c, &b).await);
        let log = crate::shown::drain_log(dir.path());
        assert!(log.len() == 1 && log[0].contains(&b.id), "{log:?}");
        assert!(!log[0].contains("gate: DECIDE"), "no tell text: {log:?}");
        assert!(crate::shown::drain_log(dir.path()).is_empty(), "once");
    }

    /// A newer Claude Code whose transcript says nothing this knows: neither printed for ever nor
    /// held unread.
    #[tokio::test]
    async fn a_transcript_in_an_unknown_format_ends_in_read() {
        let dir = tempfile::tempdir().unwrap();
        let (c, b) = hub_with_a_tell(dir.path(), "gate: DECIDE").await;
        let handed = dir.path().join("handed");
        let mut printed = 0;
        for _ in 0..6 {
            printed += u32::from(unread(&c, &b, dir.path()).await.is_some());
            transcript(dir.path(), "{\"v\":9,\"kind\":\"model\"}\n");
            assert_eq!(unread(&c, &b, dir.path()).await, None, "waits first");
            let mut old = crate::shown::load(&handed);
            for h in &mut old {
                h.at -= chrono::Duration::minutes(crate::shown::WAIT_MIN);
            }
            crate::shown::save(&handed, &old).unwrap();
        }
        assert_eq!(printed, crate::shown::MAX_SHOWS);
        assert!(is_read(&c, &b).await);
        assert_eq!(crate::shown::drain_log(dir.path()).len(), 1);
    }

    /// No transcript to read: printed and read at once, as before #1270.
    #[tokio::test]
    async fn without_a_transcript_a_tell_is_read_as_it_is_printed() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        // None named, a missing file, and a directory.
        for t in [
            std::path::PathBuf::new(),
            at("none.jsonl"),
            dir.path().to_path_buf(),
        ] {
            let (c, b) = hub_with_a_tell(dir.path(), "gate: DECIDE").await;
            let out = unread_with(&c, &b, "p", &at("lock"), &at("handed"), &t).await;
            assert!(out.is_some_and(|o| o.contains("gate: DECIDE")), "{t:?}");
            assert!(is_read(&c, &b).await, "{t:?}");
            let again = unread_with(&c, &b, "p", &at("lock"), &at("handed"), &t).await;
            assert_eq!(again, None, "{t:?}");
        }
    }

    /// `/clear` starts another transcript: a tell printed into the old one is printed again.
    #[tokio::test]
    async fn a_new_session_gets_a_tell_the_old_one_never_showed() {
        let dir = tempfile::tempdir().unwrap();
        let (c, b) = hub_with_a_tell(dir.path(), "gate: DECIDE").await;
        assert!(unread(&c, &b, dir.path()).await.is_some());
        assert!(unread(&c, &b, dir.path()).await.is_none());
        let at = |name: &str| dir.path().join(name);
        let other = |t: &'static str| {
            let (c, b, lock, handed, t) = (&c, &b, at("lock"), at("handed"), at(t));
            async move { unread_with(c, b, "p", &lock, &handed, &t).await }
        };
        std::fs::write(at("new.jsonl"), "").unwrap();
        assert!(other("new.jsonl").await.is_some());
    }

    /// A turn's end acks what its last tool call showed, and nothing that was not shown.
    #[tokio::test]
    async fn a_turns_end_acks_the_tells_its_last_call_showed() {
        use crate::shown::tests::context;
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            dir: dir.path().to_path_buf(),
        };
        let (c, b) = hub_with_a_tell(dir.path(), "gate: DECIDE").await;
        let (lock, handed) = (dir.path().join("lock"), handed_file(&paths, &b.id));
        transcript(dir.path(), "");
        let t = dir.path().join("t.jsonl");
        let out = unread_with(&c, &b, "p", &lock, &handed, &t).await.unwrap();
        let spool = || std::fs::read_to_string(paths.spool()).unwrap_or_default();
        queue_shown(&paths, "p", &b.id);
        assert!(!spool().contains("msg.read"));
        transcript(dir.path(), &context(&added(&out)));
        queue_shown(&paths, "p", &b.id);
        assert_eq!(spool().matches("msg.read").count(), 1, "{}", spool());
        queue_shown(&paths, "p", &b.id);
        assert_eq!(spool().matches("msg.read").count(), 1);
    }

    /// The hook wired in user and project settings runs twice at once (#1231): one copy prints
    /// the tell, the other nothing.
    #[tokio::test]
    async fn two_unread_hooks_at_once_print_a_tell_once() {
        let dir = tempfile::tempdir().unwrap();
        let (c, b) = hub_with_a_tell(dir.path(), "gate: DECIDE").await;
        let (one, two) = tokio::join!(unread(&c, &b, dir.path()), unread(&c, &b, dir.path()));
        let shown = [one, two]
            .iter()
            .flatten()
            .filter(|o| o.contains("gate: DECIDE"))
            .count();
        assert_eq!(shown, 1, "the tell printed {shown} times");
    }

    /// A holder that died left no lock behind: the next hook still hands the tell over.
    #[tokio::test]
    async fn a_dropped_unread_lock_blocks_no_tell() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("lock");
        let (c, b) = hub_with_a_tell(dir.path(), "gate: DECIDE").await;
        drop(
            crate::lock::lock_file(&lock, Duration::ZERO, "x")
                .await
                .unwrap(),
        );
        let out = unread(&c, &b, dir.path()).await.expect("the tell");
        assert!(out.contains("gate: DECIDE"));
    }

    #[test]
    fn only_a_turn_that_ends_with_nothing_in_flight_is_still() {
        let dir = tempfile::tempdir().unwrap();
        let (data, id) = (dir.path(), "agent:h/s/a");
        let note = |signal: &str, input: Value| note_still(data, id, signal, &input);
        let still = || still_file(data, id).exists();
        note("turn_end", json!({ "background_tasks": [] }));
        assert!(still());
        note(
            "turn_end",
            json!({ "background_tasks": [{ "type": "subagent" }] }),
        );
        assert!(!still(), "a subagent runs");
        note("turn_end", json!({ "background_tasks": [] }));
        note(
            "turn_end",
            json!({ "background_tasks": [], "agent_id": "x" }),
        );
        assert!(still(), "a subagent's own stop says nothing");
        note("prompt", json!({}));
        assert!(!still(), "a turn began");
        note("turn_end", json!({}));
        assert!(!still(), "a program that does not say");
    }
}
