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
            for p in peers::dialed(&dir.join(peers::DIALED))? {
                println!("{}  {}  remind after {}h", p.name, p.url, p.remind_hours);
            }
        }
    }
    Ok(())
}
