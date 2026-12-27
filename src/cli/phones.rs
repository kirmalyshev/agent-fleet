//! `agent-fleet pair` and `devices` (#1853): the operator's side of the hub's phones.

use anyhow::{Context, Result, bail};
use qrcode::render::unicode::Dense1x2;
use qrcode::{EcLevel, QrCode};
use reqwest::StatusCode;
use serde_json::{Value, json};

use super::ctx::Ctx;
use super::remote_board::person_reads;
use crate::cli::DevicesCmd;
use crate::client::Refused;

/// Refused without a person at the terminal, so the code lands in no agent's transcript. An
/// accident guard, not a boundary: whoever holds the shared token can ask the hub itself.
pub(crate) async fn pair(ctx: &Ctx) -> Result<()> {
    if !person_reads() {
        bail!(
            "pair prints a code that lets a phone type into this machine's terminals: run it \
             yourself, in a terminal of your own, not in an agent's pane"
        );
    }
    let answer = ctx.client()?.post_json("/phones/pair", &json!({})).await;
    let answer = answer.map_err(from_an_older_hub)?;
    let link = answer["link"].as_str().context("the hub sent no link")?;
    let minutes = answer["minutes"].as_u64().unwrap_or(10);
    println!(
        "{}\n\n{link}\n\nScan it with the app, or open the link on the phone. It pairs one \
         phone, within {minutes} minutes.\nWhoever gets it can type into this machine's \
         terminals: show it to nobody.",
        picture(link)?
    );
    Ok(())
}

/// The QR code of `link`, black on white whatever the terminal's colours are.
fn picture(link: &str) -> Result<String> {
    let code = QrCode::with_error_correction_level(link, EcLevel::L)
        .map_err(|e| anyhow::anyhow!("the link makes no QR code: {e}"))?;
    let lines: Vec<String> = code
        .render::<Dense1x2>()
        .build()
        .lines()
        .map(|line| format!("\x1b[30;107m{line}\x1b[0m"))
        .collect();
    Ok(lines.join("\n"))
}

pub(crate) async fn devices(ctx: &Ctx, cmd: Option<&DevicesCmd>) -> Result<()> {
    let client = ctx.client()?;
    match cmd {
        None => {
            let answer = client.phones().await.map_err(from_an_older_hub)?;
            print!("{}", table(&answer));
        }
        Some(DevicesCmd::Remove { name }) => {
            let body = json!({ "name": name });
            let answer = client.post_json("/phones/remove", &body).await;
            let answer = answer.map_err(from_an_older_hub)?;
            if answer["removed"] != true {
                bail!("no paired phone is called {name:?}; `agent-fleet devices` lists them");
            }
            println!("removed {name}: its connections are closed");
        }
    }
    Ok(())
}

fn from_an_older_hub(e: anyhow::Error) -> anyhow::Error {
    match e.downcast_ref::<Refused>() {
        Some(r) if r.status == StatusCode::NOT_FOUND => {
            e.context("this hub is older than phones: update it")
        }
        _ => e,
    }
}

fn table(answer: &Value) -> String {
    let devices = answer["devices"].as_array().map(Vec::as_slice);
    let devices = devices.unwrap_or_default();
    if devices.is_empty() {
        return "no phone is paired\n".into();
    }
    // To the minute, in UTC.
    let when = |v: &Value| {
        let at = v.as_str().and_then(|s| s.get(..16));
        at.map_or_else(|| "never".into(), |s| format!("{}Z", s.replace('T', " ")))
    };
    let mut out = format!("{:<24} {:<18} last seen\n", "name", "paired");
    for d in devices {
        // A name is the phone's own word: nothing of it may act on the terminal.
        let name = crate::files::clean_name(d["name"].as_str().unwrap_or("?"));
        out += &format!(
            "{name:<24} {:<18} {}\n",
            when(&d["paired_at"]),
            when(&d["last_seen"])
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_has_a_line_for_each_phone_and_keeps_a_name_from_the_terminal() {
        let answer = json!({"devices": [
            {"name": "a\u{1b}[2J", "paired_at": "2026-12-25T09:30:11Z", "last_seen": null},
        ]});
        let out = table(&answer);
        assert!(!out.contains('\u{1b}'), "{out:?}");
        assert!(out.contains("2026-12-25 09:30Z"), "{out}");
        assert!(out.trim_end().ends_with("never"), "{out}");
        assert_eq!(table(&json!({"devices": []})), "no phone is paired\n");
    }

    #[test]
    fn the_code_is_drawn_black_on_white() {
        let drawn = picture("agentfleet://pair?v=1&a=host:1&k=00&c=00").unwrap();
        assert!(drawn.lines().count() > 10);
        assert!(drawn.lines().all(|l| l.starts_with("\x1b[30;107m")));
    }
}
