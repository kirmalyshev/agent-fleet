//! `agent-fleet hand-over`: ask this computer's host to remove a folder of your own scratch.

use crate::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(crate) async fn run(ctx: &Ctx) -> Result<()> {
    let Cmd::HandOver { folder } = &ctx.cli.cmd else {
        unreachable!()
    };
    let folder = std::path::absolute(folder)?;
    let said = ask(&ctx.paths.dir.join(sweep::handover::SOCKET), &folder).await?;
    if let Some(why) = said.strip_prefix("no ") {
        bail!("{} stays: {why}", folder.display());
    }
    let bytes: u64 = said
        .strip_prefix("ok ")
        .and_then(|b| b.parse().ok())
        .with_context(|| format!("the host answered {said:?}: see whether the folder is there"))?;
    println!("removed {} ({bytes} bytes)", folder.display());
    Ok(())
}

async fn ask(socket: &std::path::Path, folder: &std::path::Path) -> Result<String> {
    let mut conn = tokio::net::UnixStream::connect(socket).await.context(
        "no host on this computer takes hand-overs (it is not running, or older than this command)",
    )?;
    let folder = folder.to_str().context("the folder's path is not UTF-8")?;
    conn.write_all(folder.as_bytes()).await?;
    conn.shutdown().await?;
    let mut said = String::new();
    conn.read_to_string(&mut said).await?;
    Ok(said)
}
