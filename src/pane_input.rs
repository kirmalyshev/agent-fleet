//! What a browser types into a pane (#1397, #2500), and the one way it is written: the hub's for
//! its own panes, a host's for the panes its owner lets the hub type into. Which may be written
//! at all is the caller's to say ([`Gate`]), and it is asked before each write.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::mux::view::View;

/// What the browser may send: never a pane id, never a command.
#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Input {
    /// Bytes as typed.
    Text {
        text: String,
    },
    /// Bracketed when the program in the pane asked for bracketed paste.
    Paste {
        text: String,
    },
    /// An uploaded file (#1713), pasted as a terminal pastes a dropped one, with no Enter.
    File {
        file: String,
    },
    /// The composer's message (#1465): the text and the files as one bracketed paste, then
    /// Enter, typed only once the paste was written. One message, so a refused paste is never
    /// followed by an Enter.
    Send {
        text: String,
        #[serde(default)]
        files: Vec<String>,
        /// The person chose to send text to a pane that waits at a prompt.
        #[serde(default)]
        anyway: bool,
    },
    /// Encoded for the pane's cursor-key mode.
    Key {
        key: Arrow,
    },
    /// The recent output; `lines` asks for less than all of it, for a phone's Read.
    History {
        #[serde(default)]
        lines: Option<u32>,
    },
    /// Hold the pane at this size, which its own terminal shows too; only on a press.
    Fit {
        cols: u16,
        rows: u16,
    },
    Release,
    /// Answered at once with `probed`: the page asks whether this socket still reaches the hub.
    Probe,
}

/// One message and the page's number for it: `typed` and `refused` name it back.
#[derive(Deserialize, Serialize)]
pub(crate) struct Sent {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) n: Option<u64>,
    #[serde(flatten)]
    pub(crate) input: Input,
}

impl Input {
    fn is_plain(&self) -> bool {
        matches!(self, Input::Text { text } if printable(text))
    }
}

fn printable(text: &str) -> bool {
    !text.chars().any(char::is_control)
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Arrow {
    Up,
    Down,
    Left,
    Right,
}

impl Arrow {
    fn name(&self) -> &'static str {
        match self {
            Arrow::Up => "up",
            Arrow::Down => "down",
            Arrow::Left => "left",
            Arrow::Right => "right",
        }
    }
}

/// What stands between the browser and one pane.
pub(crate) trait Gate: Sync {
    /// Why nothing may be written into the pane now, if so. Asked right before each write.
    fn may(&self) -> impl Future<Output = Result<(), String>> + Send;
    /// Whether the agent waits at a prompt, where a paste and an Enter would pick an answer.
    fn blocked(&self) -> bool;
    /// What is pasted for an uploaded file; `None` for one there is none of.
    fn file(&self, file: &str) -> Option<String>;
}

/// What became of one input.
pub(crate) enum Took {
    /// Written: its number is confirmed.
    Written,
    /// Nothing was to be written and nothing is to be said.
    Quiet,
    /// This is said back, under the input's number.
    Answer(String),
}

pub(crate) trait Typist: Sync {
    fn take(&self, input: Input) -> impl Future<Output = Took> + Send;
}

pub(crate) fn refused(why: &str) -> String {
    json!({ "type": "refused", "reason": why }).to_string()
}

fn at_prompt() -> String {
    json!({ "type": "refused", "reason": "the agent waits at a prompt", "blocked": true })
        .to_string()
}

/// Everything numbered up to `n` is written to the pane, or was refused by a message before this one.
fn confirmed(n: u64) -> String {
    json!({ "type": "typed", "n": n }).to_string()
}

/// Writes what `input` types, once the gate lets it.
pub(crate) async fn write(gate: &impl Gate, target: &View, input: Input) -> Took {
    let written = match input {
        Input::Send {
            text,
            files,
            anyway,
        } => {
            // The page's state is seconds old: the gate asks its own, now.
            if !anyway && gate.blocked() {
                return Took::Answer(at_prompt());
            }
            compose(gate, target, &text, &files, anyway).await
        }
        typed => match gate.may().await {
            Ok(()) => match typed {
                Input::Text { text } => target.text(&text).await,
                Input::Paste { text } => target.paste(&text).await,
                Input::File { file } => match gate.file(&file) {
                    Some(path) => target.paste(&path).await,
                    None => Err("the hub no longer has that file".into()),
                },
                Input::Key { key } => target.key(key.name()).await,
                Input::Send { .. }
                | Input::History { .. }
                | Input::Fit { .. }
                | Input::Release
                | Input::Probe => return Took::Quiet,
            },
            Err(why) => Err(why),
        },
    };
    match written {
        Ok(()) => Took::Written,
        Err(why) => Took::Answer(refused(&why)),
    }
}

/// The composer's message as one paste: the words, then each file's path. A line ends as the
/// Enter key does, and no other control is let in, so nothing can end the bracket early.
fn message(gate: &impl Gate, text: &str, files: &[String]) -> Result<String, String> {
    let text = text.replace("\r\n", "\n");
    let text: String = text
        .chars()
        .filter_map(|c| match c {
            '\n' => Some('\r'),
            '\t' => Some(c),
            c => (!c.is_control()).then_some(c),
        })
        .collect();
    let mut out = text.trim().to_string();
    if !files.is_empty() {
        if !out.is_empty() {
            out.push('\r');
        }
        for file in files {
            out.push_str(
                &gate
                    .file(file)
                    .ok_or("the hub no longer has a file of it")?,
            );
        }
    }
    if out.is_empty() {
        return Err("there is nothing to send".into());
    }
    Ok(out)
}

/// Pastes the message, then types Enter. Both are asked again between the two: an agent that left
/// after the paste must not leave an Enter to a shell, and a prompt that came up must not take it.
async fn compose(
    gate: &impl Gate,
    target: &View,
    text: &str,
    files: &[String],
    anyway: bool,
) -> Result<(), String> {
    gate.may().await?;
    target.paste(&message(gate, text, files)?).await?;
    let entered = match gate.may().await {
        Ok(()) if !anyway && gate.blocked() => Err("the agent waits at a prompt".into()),
        Ok(()) => target.text("\r").await,
        Err(why) => Err(why),
    };
    entered.map_err(|why| format!("it was pasted into the pane, but Enter was not typed: {why}"))
}

/// Types what comes in, one call at a time, so the pane gets it in the order typed, and says on
/// `out` what was written and what was not. Ends when either side of it is closed.
pub(crate) async fn type_in<M: From<String> + Send>(
    typist: impl Typist,
    mut inputs: mpsc::Receiver<(Input, Option<u64>)>,
    out: mpsc::Sender<M>,
) {
    let mut held = None;
    // The last number written and not yet said. It waits for room, never the typing.
    let mut unsaid = None;
    loop {
        let next = match held.take() {
            Some(input) => Some(input),
            None => loop {
                tokio::select! {
                    room = out.reserve(), if unsaid.is_some() => {
                        let Ok(room) = room else { return };
                        if let Some(n) = unsaid.take() {
                            room.send(confirmed(n).into());
                        }
                    }
                    input = inputs.recv() => break input,
                }
            },
        };
        let Some((mut input, mut n)) = next else {
            return;
        };
        // A call can take 100 ms while panes render: what was typed meanwhile goes as one
        // write. Enter and every control key stay their own write, so a program cannot read a
        // burst ending in one as a paste.
        while input.is_plain() {
            let Ok(more) = inputs.try_recv() else { break };
            match (&mut input, more) {
                (Input::Text { text }, (Input::Text { text: more }, last)) if printable(&more) => {
                    text.push_str(&more);
                    n = last;
                }
                (_, other) => {
                    held = Some(other);
                    break;
                }
            }
        }
        let answer = match typist.take(input).await {
            Took::Quiet => None,
            Took::Written => {
                unsaid = n.or(unsaid);
                if let Some(written) = unsaid
                    && let Ok(room) = out.try_reserve()
                {
                    room.send(confirmed(written).into());
                    unsaid = None;
                }
                None
            }
            Took::Answer(answer) => Some(answer),
        };
        if let Some(mut answer) = answer {
            // What was written before it is said first, so it does not cover this one.
            if let Some(written) = unsaid.take()
                && out.send(confirmed(written).into()).await.is_err()
            {
                return;
            }
            if let Some(n) = n
                && let Ok(Value::Object(mut said)) = serde_json::from_str(&answer)
            {
                said.insert("n".into(), n.into());
                answer = Value::Object(said).to_string();
            }
            if out.send(answer.into()).await.is_err() {
                return;
            }
        }
    }
}
