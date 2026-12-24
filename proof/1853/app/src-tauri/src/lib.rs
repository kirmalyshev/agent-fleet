//! Throwaway (#1853 step 1): one window on the loopback forwarder. The page is the hub's board,
//! and no capability is declared, so it may call nothing of Tauri's.

use af_tunnel::forwarder::{Forwarder, Pairing};
use af_tunnel::unhex;
use tauri::{WebviewUrl, WebviewWindowBuilder};

/// Written by the job: gateway address, hub public key, phone private key, one a line.
const PAIRING: &str = include_str!("../pairing.txt");

fn pairing() -> Result<Pairing, Box<dyn std::error::Error>> {
    let mut lines = PAIRING.lines();
    let mut next = || lines.next().ok_or("pairing.txt is short");
    Ok(Pairing {
        gateway: next()?.to_owned(),
        hub_public: unhex(next()?)?,
        private: unhex(next()?)?,
    })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let forwarder = Forwarder::bind(pairing()?)?;
            let origin = forwarder.origin();
            let url = forwarder.launch_url().parse()?;
            tauri::async_runtime::spawn(async move {
                if let Err(e) = forwarder.run().await {
                    eprintln!("forwarder ended: {e:#}");
                }
            });
            WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url))
                // The page stays on the forwarder.
                .on_navigation(move |to| to.origin().ascii_serialization() == origin)
                .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("the app ended");
}
