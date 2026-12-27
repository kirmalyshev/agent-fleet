//! `agent-fleet said` (#2509): what was typed in panes and answered, to read and to forget. An
//! agent sees and forgets only its own pane's; a lead does not read its team's.

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::cli::SaidCmd;
use crate::event::ActorKind;
use crate::*;

/// Said once where the text is shown.
const SHORT_PASSWORDS: &str = "Passwords and tokens are masked by their form; a short password typed \
     bare, in words, is not recognised. To delete a text: agent-fleet said forget <id>.";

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
    let me = ctx.me().await?;
    let me = (me.kind == ActorKind::Agent).then_some(me.id);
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
}
