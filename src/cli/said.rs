//! `agent-fleet said` (#2509): what was typed in panes and answered, to read and to forget. An
//! agent sees and forgets only its own pane's; a lead does not read its team's. A person at a
//! terminal of their own has all agents'.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::cli::SaidCmd;
use crate::cli::remote_board::person_reads;
use crate::*;

/// Said once where the text is shown.
const SHORT_PASSWORDS: &str = "Passwords and tokens are masked by their form; a short password typed \
     bare, in words, is not recognised. To delete a text: agent-fleet said forget <id>.";

/// The agent the caller is, `None` for a person: at a terminal of their own ([`person_reads`])
/// and naming no `--as`. `agent` is asked only otherwise.
async fn caller(
    person: bool,
    named_as: bool,
    agent: impl Future<Output = Result<String>>,
) -> Result<Option<String>> {
    if person && !named_as {
        return Ok(None);
    }
    agent.await.map(Some).context(
        "no agent's pane: a person runs it in a terminal of their own, outside every agent, \
         with no pipe",
    )
}

/// The agent the caller is held to: itself when it is one, else the one it named.
fn pane_of(me: Option<String>, named: Option<&str>) -> Result<Option<String>> {
    match (me, named) {
        (Some(me), Some(named)) if me != named => {
            bail!("an agent reads and forgets only what was said in its own pane")
        }
        (Some(me), _) => Ok(Some(me)),
        (None, named) => Ok(named.map(str::to_string)),
    }
}

pub(crate) async fn said(ctx: &Ctx) -> Result<()> {
    let Cmd::Said { cmd } = &ctx.cli.cmd else {
        unreachable!()
    };
    let agent = async { Ok(ctx.me().await?.id) };
    let me = caller(person_reads(), ctx.cli.me.is_some(), agent).await?;
    match cmd {
        SaidCmd::Ls { agent, day } => {
            let agent = pane_of(me, agent.as_deref())?;
            let day = day.map(|d| d.to_string());
            let mut which: Vec<(&str, &str)> = Vec::new();
            which.extend(agent.as_deref().map(|a| ("agent", a)));
            which.extend(day.as_deref().map(|d| ("day", d)));
            let found = ctx.client()?.said(&which).await?;
            println!("{SHORT_PASSWORDS}\n");
            for record in &found {
                println!("{}", line(record));
            }
        }
        SaidCmd::Forget { id, day, agent } => {
            let agent = pane_of(me, agent.as_deref())?;
            let which = json!({ "id": id, "day": day, "agent": agent });
            let done = ctx.client()?.post_json("/said/forget", &which).await?;
            println!("forgotten: {}", done["forgotten"]);
            if done["cleared"] == false {
                println!(
                    "A reader stood in the way: the old pages may still be in the hub's write-ahead file. Run the same command again."
                );
            }
        }
    }
    Ok(())
}

/// One record as `said ls` prints it.
fn line(record: &Value) -> String {
    let at = |key: &str| record["event"][key].as_str().unwrap_or("-");
    let text = match record["text"].as_str() {
        Some(text) => ui::visible(text).replace('\n', "\n    "),
        None => "(forgotten)".into(),
    };
    format!(
        "{} {} {} {}\n    {text}",
        at("id"),
        at("ts"),
        record["event"]["actor"]["id"].as_str().unwrap_or("-"),
        record["event"]["data"]["speaker"].as_str().unwrap_or("-"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_is_held_to_its_own_pane_and_a_person_is_not() {
        let me = || Some("agent:h/s/a".to_string());
        assert_eq!(pane_of(me(), None).unwrap(), me());
        assert!(pane_of(me(), Some("agent:h/s/b")).is_err());
        assert_eq!(pane_of(None, None).unwrap(), None);
    }

    #[tokio::test]
    async fn a_person_at_their_terminal_is_held_to_no_agent() {
        let a = || async { Ok("agent:h/s/a".to_string()) };
        let none = || async { anyhow::bail!("no pane") };
        assert_eq!(caller(true, false, none()).await.unwrap(), None);
        // An agent, and a person who says who they are.
        let held = Some("agent:h/s/a".to_string());
        assert_eq!(caller(false, false, a()).await.unwrap(), held);
        assert_eq!(caller(true, true, a()).await.unwrap(), held);
        // A pipe or a script outside every pane is neither.
        assert!(caller(false, false, none()).await.is_err());
    }
}
