//! `peek`: print what is on the screen of an agent of this machine. It only reads: the
//! multiplexer's `agent.read`, and nothing of the screen goes into an event or a log (#1884).

use std::path::PathBuf;

use crate::cli::ctx::resolve_in;
use crate::*;

/// The pane of an agent of this machine, and the session it is in.
#[derive(Debug, PartialEq)]
struct Where {
    id: String,
    session: String,
    pane: String,
}

/// Where `name`'s screen is, as `s` has it; refused for an agent that is not up, runs on
/// another machine than `here` or has no pane.
fn locate(s: State, here: &str, name: &str) -> Result<Where> {
    let s = Ok(s);
    let id = resolve_in(&s, name)?;
    let s = s?;
    let Some(agent) = s.agents.get(&id) else {
        bail!("no agent {id} is up (see `agent-fleet ps`)");
    };
    if agent.host != here {
        bail!(
            "{id} runs on {}, and this is {here}: peek reads the screens of its own machine only",
            agent.host
        );
    }
    let session = agent_id::agent_place(&id)
        .with_context(|| format!("{id} names no session"))?
        .1
        .to_string();
    let pane = agent
        .pane
        .clone()
        .with_context(|| format!("{id} has no pane to read"))?;
    Ok(Where { id, session, pane })
}

/// `screen` with nothing a terminal would act on: escape sequences and every control character
/// but the line break and the tab are removed, whatever the multiplexer already stripped.
fn printable(screen: &str) -> String {
    crate::program::screen::plain(screen)
        .chars()
        .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect()
}

/// The visible screen of `at` through `mux`, safe to print.
async fn read(mux: &mux::Mux, at: &Where) -> Result<String> {
    let Where { id, pane, .. } = at;
    let got = crate::stuck::read_visible(mux, pane).await.map_err(|e| {
        if mux::mux_gone(
            &e,
            &["pane_not_found", "agent_not_found", "terminal_not_found"],
        ) {
            anyhow::anyhow!("the pane {pane} of {id} is gone")
        } else {
            e.context(format!("could not read the screen of {id} (pane {pane})"))
        }
    })?;
    // The reply itself is not quoted: it may hold the screen.
    let text = got["read"]["text"].as_str().with_context(|| {
        format!("the multiplexer's reply for {id} (pane {pane}) holds no screen text")
    })?;
    Ok(printable(text))
}

/// The socket of herdr session `session`: from this pane's own socket inside herdr, else as
/// herdr names it.
fn herdr_socket(session: &str) -> Result<PathBuf> {
    let own = std::env::var_os("HERDR_SOCKET_PATH").map(PathBuf::from);
    if let (Some(own), Some(own_session)) = (own, agent_id::session_here(|k| std::env::var(k).ok()))
        && let Some(sock) = crate::kill::session_socket(&own, &own_session, session)
    {
        return Ok(sock);
    }
    let out = std::process::Command::new("herdr")
        .args(["--session", session, "status", "server", "--json"])
        .output()
        .context("herdr status server")?;
    let got: serde_json::Value =
        serde_json::from_slice(&out.stdout).context("herdr status server --json")?;
    got["socket"]
        .as_str()
        .map(Into::into)
        .context("herdr status server names no socket")
}

/// This machine's multiplexer, as its host runs it, for `session`.
fn mux_of(ctx: &Ctx, session: &str) -> Result<mux::Mux> {
    use crate::fleet_config::MuxKind;
    let dir = crate::fleet_config::machine_dir(&ctx.cli.instance);
    let kind = match &dir {
        Some(d) => crate::fleet_config::mux_kind(d)?,
        None => MuxKind::Herdr,
    };
    let socket = match kind {
        MuxKind::Herdr => Some(herdr_socket(session)?),
        _ => None,
    };
    let t3code = match (&dir, kind) {
        (Some(d), MuxKind::T3Code) => mux::t3_settings(d, &ctx.paths.dir)?,
        _ => None,
    };
    let app = match (&dir, kind) {
        (Some(d), MuxKind::HerdrApp) => mux::app_settings(d, &ctx.paths.dir)?,
        _ => None,
    };
    mux::for_host(kind, socket, &ctx.cli.instance, session, t3code, app)
}

pub(crate) async fn run(ctx: &Ctx, name: &str) -> Result<()> {
    let at = locate(ctx.state_to_show().await?, &ctx.host_name(), name)?;
    let screen = read(&mux_of(ctx, &at.session)?, &at).await?;
    println!("{}", screen.trim_end());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_control_character_but_the_line_break_and_tab_is_printed() {
        let screen = "a\x1b[31mred\x1b[0m\tb\r\n\x1b]0;title\x07\u{9b}2J\x07\x08\x7f\x1bc end";
        let got = printable(screen);
        assert!(got.starts_with("ared\tb\n"), "{got:?}");
        assert!(got.ends_with("end"), "{got:?}");
        assert!(
            !got.chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t'),
            "{got:?}"
        );
    }
}
