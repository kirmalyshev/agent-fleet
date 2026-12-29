//! The card check of `hook signal` on `Stop` (#1538): a coordinator or a lead whose last message
//! leaves the operator a step (`steps`) with no card for it is told to raise one and the turn
//! goes on. One step is covered by a card of its own raised or named in the turn, or an open card
//! on the operator's board named in the message. Of several steps each needs its own: named in
//! its paragraph, or raised in the turn (#2565). It rides the `Stop` hook every fleet claude already has, so an update of the
//! binary reaches running agents. Once a turn: the retry carries `stop_hook_active`. Silent for
//! implementers, other programs, subagents and on any error.

use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::client::Paths;
use crate::event::Level;
use crate::state::{AskState, State};

mod steps;
use steps::steps;

/// The cap on one check; past it the turn ends unchecked.
const BUDGET: Duration = Duration::from_secs(3);

/// What the refused agent reads.
fn reason(root: bool, answers: &crate::decide::Answers) -> String {
    format!(
        "{REASON} A step that is not the operator's gets no card. {}",
        crate::decide::whose_it_is(root, answers)
    )
}

const REASON: &str = "agent-fleet: your last message leaves the operator a step (a question, a `! <command>`, a request to act, an item of what waits for them) that has no card. Each step is a card in the same turn: raise it now with `agent-fleet ask <task> \"<question>\" --rule \"<rule>\" --why \"<one sentence>\" --option ... --rec ... --context ...`, then say it in chat and name the card id beside that step. If its card is already open, name the id there (`agent-fleet ask ls`). If your message asks the operator nothing, end the turn again: this check does not repeat.";

/// The hook's stdout for a `Stop` that must not end the turn, else `None`.
pub async fn hook(
    paths: &Paths,
    hub: Option<&str>,
    token_file: Option<&Path>,
    host: &str,
    machine: Option<&Path>,
    input: &str,
    var: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let v: Value = serde_json::from_str(input).ok()?;
    if v["hook_event_name"] != "Stop" || v["stop_hook_active"] == true || !v["agent_id"].is_null() {
        return None;
    }
    let message = v["last_assistant_message"].as_str()?;
    let steps = steps(message);
    if steps.is_empty() {
        return None;
    }
    let transcript = v["transcript_path"].as_str()?;
    let began = tokio::time::Instant::now();
    let (client, state, agent) = tokio::time::timeout(BUDGET, async {
        let (agent, program) = super::who_with(host, var, Some(&paths.dir)).await?;
        // Where its `Stop` cannot be refused, the host tells it the same (`idle::tell_whose`).
        if !crate::program::Program::of(&program).is_some_and(|p| p.stop_check) {
            return None;
        }
        let token = super::cli_token(paths, token_file)?;
        let url = hub.map(str::to_string).unwrap_or_else(|| paths.hub_url());
        let client = crate::client::Client::new(&url, token, paths.spool());
        let state = client.state().await.ok()?;
        let turn = turn(&std::fs::read_to_string(transcript).ok()?)?;
        uncarded(&state, &agent, message, &steps, &turn).then_some((client, state, agent))
    })
    .await
    .ok()??;
    // From here the turn is refused; only whose the step may be is still looked up.
    let repos = machine.map(crate::fleet_config::registered);
    let repos = repos.and_then(Result::ok).unwrap_or_default();
    let at = crate::broadcast::checkout_of(&state, &agent, &repos);
    let left = BUDGET.saturating_sub(began.elapsed());
    let on = crate::writers::WRITERS_ON;
    let reason = reason_within(left, &client, machine, at, state.is_root(&agent), on).await;
    Some(json!({ "decision": "block", "reason": reason }).to_string())
}

/// [`reason`], with who decides what as far as it is known within `left`.
async fn reason_within(
    left: Duration,
    client: &crate::client::Client,
    machine: Option<&Path>,
    at: Option<(&str, &Path)>,
    root: bool,
    on: bool,
) -> String {
    let asked = crate::decide::asked(client, machine, at, on);
    let answers = tokio::time::timeout(left, asked).await;
    reason(root, &answers.unwrap_or_default())
}

/// The turn a `Stop` ends, as the session's transcript has it.
struct Turn {
    start: DateTime<Utc>,
    /// What the agent wrote in it: its texts and its tool calls' inputs, not the tools' output
    /// (`ask ls` names every card).
    said: String,
}

/// The entries after the last prompt, or `None` without one.
fn turn(transcript: &str) -> Option<Turn> {
    let mut said = String::new();
    for line in transcript.lines().rev() {
        let Ok(e) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if e["isSidechain"] == true {
            continue;
        }
        let content = &e["message"]["content"];
        let blocks = content.as_array().into_iter().flatten();
        match e["type"].as_str() {
            Some("assistant") => {
                for b in blocks {
                    match b["type"].as_str() {
                        Some("text") => said.push_str(b["text"].as_str().unwrap_or_default()),
                        Some("tool_use") => said.push_str(&b["input"].to_string()),
                        _ => {}
                    }
                    said.push('\n');
                }
            }
            // Not a compaction's summary: the turn it was written in began before it.
            Some("user") if e["isCompactSummary"] != true && crate::shown::is_prompt(&e) => {
                let start = e["timestamp"].as_str()?.parse().ok()?;
                return Some(Turn { start, said });
            }
            _ => {}
        }
    }
    None
}

/// Whether `agent`, a coordinator or a lead, left one of `steps` without a card. An open card of
/// another agent on the operator's board counts where it is named, as a coordinator does who
/// passes on a worker's question: the operator reads the id there (#1461).
fn uncarded(state: &State, agent: &str, message: &str, steps: &[String], turn: &Turn) -> bool {
    if state
        .roles
        .get(agent)
        .is_none_or(|r| r.level == Level::Implementer)
    {
        return false;
    }
    let raised = |a: &AskState| a.ask().by == agent && a.ask().since >= turn.start;
    // Named to the operator, a card asks them only while it is open and theirs to answer.
    let shows = |a: &AskState| {
        raised(a)
            || a.open()
                .is_some_and(|ask| ask.by == agent || ask.addressee.is_none())
    };
    let names = |text: &str| {
        state
            .asks
            .iter()
            .any(|(id, a)| text.contains(id.as_str()) && shows(a))
    };
    if steps.len() > 1 {
        let spare = state
            .asks
            .iter()
            .filter(|(id, a)| raised(a) && !steps.iter().any(|step| step.contains(id.as_str())));
        return steps.iter().filter(|step| !names(step)).count() > spare.count();
    }
    !names(message)
        && !state.asks.iter().any(|(id, a)| {
            raised(a)
                || a.ask().by == agent && a.open().is_some() && turn.said.contains(id.as_str())
        })
}

#[cfg(test)]
mod tests;
