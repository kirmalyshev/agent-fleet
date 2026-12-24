//! `gateway keys <dir>` makes the hub's and the phone's key pairs.
//! `gateway serve <dir> <listen> <hub> <token file>` serves the paired phone.

use std::path::Path;

use af_tunnel::{gateway, hex, keypair, unhex};
use anyhow::{Context, Result, bail};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["keys", dir] => {
            let dir = Path::new(dir);
            std::fs::create_dir_all(dir)?;
            for who in ["hub", "phone"] {
                let keys = keypair()?;
                std::fs::write(dir.join(format!("{who}.key")), hex(&keys.private))?;
                std::fs::write(dir.join(format!("{who}.pub")), hex(&keys.public))?;
            }
            Ok(())
        }
        ["serve", dir, listen, hub, token] => {
            let read = |name: &str| -> Result<Vec<u8>> {
                unhex(&std::fs::read_to_string(Path::new(dir).join(name)).context("read a key")?)
            };
            let config = gateway::Config {
                private: read("hub.key")?,
                phones: vec![read("phone.pub")?],
                hub: hub.to_owned(),
                token: std::fs::read_to_string(token)?.trim().to_owned(),
            };
            tokio::runtime::Runtime::new()?.block_on(async {
                let listener = tokio::net::TcpListener::bind(listen).await?;
                gateway::run(listener, config).await
            })
        }
        _ => bail!("usage: gateway keys <dir> | serve <dir> <listen> <hub> <token file>"),
    }
}
