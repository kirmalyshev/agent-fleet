//! The card check of `hook signal` on `Stop` (#1538): a coordinator or a lead whose last message
//! asks a question, with no card of its own raised or named in the turn and no open card on the
//! operator's board named in the message, is told to raise one and
//! the turn goes on. It rides the `Stop` hook every fleet claude already has, so an update of the
//! binary reaches running agents. Once a turn: the retry carries `stop_hook_active`. Silent for
//! implementers, other programs, subagents and on any error.

use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::client::Paths;
use crate::event::Level;
use crate::state::State;

/// The cap on one check; past it the turn ends unchecked.
const BUDGET: Duration = Duration::from_secs(3);

/// What the refused agent reads.
const REASON: &str = "agent-fleet: your last message asks a question, and this turn raised no card and named no open one. A question to the operator is a card in the same turn: raise it now with `agent-fleet ask <task> \"<question>\" --rule \"<rule>\" --why \"<one sentence>\" --option ... --rec ... --context ...`, then repeat it in chat and say it is on the board. If its card is already open, name the card id (`agent-fleet ask ls`). If your message asks the operator nothing, end the turn again: this check does not repeat.";

/// The hook's stdout for a `Stop` that must not end the turn, else `None`.
pub async fn hook(
    paths: &Paths,
    hub: Option<&str>,
    token_file: Option<&Path>,
    host: &str,
    input: &str,
    var: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let v: Value = serde_json::from_str(input).ok()?;
    if v["hook_event_name"] != "Stop" || v["stop_hook_active"] == true || !v["agent_id"].is_null() {
        return None;
    }
    let message = v["last_assistant_message"].as_str()?;
    if !asks_question(message) {
        return None;
    }
    let transcript = v["transcript_path"].as_str()?;
    tokio::time::timeout(BUDGET, async {
        let (agent, program) = super::who_with(host, var).await?;
        if program != "claude" {
            return None;
        }
        let token = super::cli_token(paths, token_file)?;
        let url = hub.map(str::to_string).unwrap_or_else(|| paths.hub_url());
        let client = crate::client::Client::new(&url, token, paths.spool());
        let state = client.state().await.ok()?;
        let turn = turn(&std::fs::read_to_string(transcript).ok()?)?;
        uncarded(&state, &agent, message, &turn)
            .then(|| json!({ "decision": "block", "reason": REASON }).to_string())
    })
    .await
    .ok()?
}

/// Whether `message` holds a question of its own: a `?` that ends a word, outside code,
/// quoted text, quote blocks and links.
fn asks_question(message: &str) -> bool {
    let mut fenced = false;
    message.lines().any(|line| {
        let line = line.trim_start();
        if line.starts_with("```") || line.starts_with("~~~") {
            fenced = !fenced;
            return false;
        }
        if fenced || line.starts_with('>') {
            return false;
        }
        let mut until = None;
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            match until {
                Some(end) if c == end => until = None,
                Some(_) => {}
                None => match c {
                    '`' | '"' => until = Some(c),
                    '«' => until = Some('»'),
                    '“' => until = Some('”'),
                    // A `?` of a URL's query is followed by none of these.
                    '?' | '？'
                        if chars
                            .peek()
                            .is_none_or(|n| n.is_whitespace() || "*_)]".contains(*n)) =>
                    {
                        return true;
                    }
                    _ => {}
                },
            }
        }
        false
    })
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
            // A prompt: not a tool's result, not a compaction's summary, and not the harness's
            // own note mid-turn (`isMeta`), which unlike a scheduled prompt has no source.
            Some("user")
                if e["isCompactSummary"] != true
                    && (e["isMeta"] != true || e["promptSource"].is_string())
                    && !{ blocks }.any(|b| b["type"] == "tool_result") =>
            {
                let start = e["timestamp"].as_str()?.parse().ok()?;
                return Some(Turn { start, said });
            }
            _ => {}
        }
    }
    None
}

/// Whether `agent`, a coordinator or a lead, raised no card in `turn` and named none of its open
/// ones there or in `message`. An open card of another agent on the operator's board counts when
/// `message` names it, as a coordinator does who passes on a worker's question: the operator reads
/// the id there (#1461).
fn uncarded(state: &State, agent: &str, message: &str, turn: &Turn) -> bool {
    if state
        .roles
        .get(agent)
        .is_none_or(|r| r.level == Level::Implementer)
    {
        return false;
    }
    !state.asks.iter().any(|(id, a)| {
        let named = message.contains(id.as_str());
        if a.ask().by == agent {
            a.ask().since >= turn.start
                || a.open().is_some() && (named || turn.said.contains(id.as_str()))
        } else {
            named && a.open().is_some_and(|ask| ask.addressee.is_none())
        }
    })
}

#[cfg(test)]
mod tests;
