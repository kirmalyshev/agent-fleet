//! `agent-fleet peer`: the links to other hubs (#2570), set up by the operator of each.

use crate::peers::{self, Dialed};
use crate::*;

/// An agent sets no link up: the one who does is the operator of each hub.
pub(crate) async fn operator_only(ctx: &Ctx) -> Result<()> {
    if let Ok(me) = ctx.me().await
        && me.kind == event::ActorKind::Agent
    {
        bail!(
            "a link between hubs is the operator's to set up: ask them, {} is an agent",
            me.id
        );
    }
    Ok(())
}

pub(crate) async fn peer(ctx: &Ctx) -> Result<()> {
    let Cmd::Peer { cmd } = &ctx.cli.cmd else {
        unreachable!()
    };
    operator_only(ctx).await?;
    let dir = &ctx.paths.dir;
    match cmd {
        cli::PeerCmd::Add {
            name,
            url,
            token_file,
            remind_hours,
        } => {
            let token = std::fs::read_to_string(token_file)
                .with_context(|| format!("read {}", token_file.display()))?;
            let new = Dialed {
                name: name.clone(),
                url: url.clone(),
                token: token.trim().into(),
                remind_hours: *remind_hours,
            };
            peers::add(dir, &new)?;
            println!(
                "this machine's hub dials {name} now; `agent-fleet tell peer:{name}/<agent> …` \
                 reaches it, and it answers over the same link. The token file may go."
            );
        }
        cli::PeerCmd::Rm { name } => {
            if peers::remove(dir, name)? {
                println!("{name} is neither dialed nor let in any more");
            } else {
                println!("there is no peer {name}");
            }
        }
        cli::PeerCmd::Ls => {
            let dialed = peers::dialed(&dir.join(peers::DIALED))?;
            let links = match ctx.client() {
                Ok(client) => client.peers().await,
                Err(e) => Err(e),
            };
            let links = links.map_err(|e| {
                println!("whether a link is up is not known, the hub gave no answer: {e:#}");
            });
            let state = |name: &str, dials: bool| match &links {
                Ok(links) => links
                    .iter()
                    .find(|l| l.name == name && l.dials == dials)
                    .map_or_else(String::new, |l| format!("  {}", said(l))),
                Err(()) => String::new(),
            };
            for p in &dialed {
                println!(
                    "{}  dials {}  remind after {}h{}",
                    p.name,
                    p.url,
                    p.remind_hours,
                    state(&p.name, true)
                );
            }
            let let_in = peers::tokens(&dir.join(peers::TOKENS))?;
            for (name, _) in &let_in {
                println!("{name}  may dial in{}", state(name, false));
            }
            if dialed.is_empty() && let_in.is_empty() {
                println!("no peers");
            }
        }
    }
    Ok(())
}

/// `up since …`, as `peer ls` says it.
fn said(link: &peers::LinkState) -> String {
    let word = if link.up { "up" } else { "down" };
    match link.since {
        Some(at) => format!("{word} since {}", at.format("%Y-%m-%d %H:%M:%SZ")),
        None => format!("{word}, not up since its hub started"),
    }
}
