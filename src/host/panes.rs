//! This machine's panes, read on the hub's board (#2500), when its owner turned it on in
//! `panes.toml`. The host dials the hub with a pane token, proves seat, life and pane itself from
//! its own fold and its own multiplexer, and sends the screen. It types nothing.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error, Message, http};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::Host;
use crate::mux::view::{Output, View, sessions};
use crate::remote_pane::{
    self, CONNECTED, LINK, MAX_MESSAGE, MAX_VIEWS, Muxes, Open, OrcaPanes, gone,
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// How often the setting is read and the pane looked at.
const CHECK: Duration = Duration::from_secs(1);
/// The hub pings every 30 s: a line this long silent is dead.
const SILENT: Duration = Duration::from_secs(75);
/// A socket that takes nothing for this long is gone.
const STALLED: Duration = Duration::from_secs(30);
/// An older hub has no such address.
const NO_SUCH_HUB: Duration = Duration::from_secs(300);
const RETRY_MAX: Duration = Duration::from_secs(30);

/// What the loop and its views work with.
#[derive(Clone)]
struct Offer {
    host: Arc<Host>,
    instance: String,
    config_dir: PathBuf,
}

/// The token to connect with, while the owner lets the panes be read.
fn allowed(config_dir: &Path) -> Option<String> {
    matches!(remote_pane::reading(config_dir), Ok(true))
        .then(|| remote_pane::token(config_dir))
        .flatten()
}

/// Run beside the host's own loops, never among them: this view is optional, and its end must
/// not end spawns, doorbells or presence.
pub(crate) async fn serve(host: Arc<Host>, instance: String) {
    let data_dir = host.cfg.data_dir.clone();
    contained(&data_dir, offer(host, instance)).await
}

/// Runs `it` apart, and says once if it stops.
async fn contained(data_dir: &Path, it: impl Future<Output = ()> + Send + 'static) {
    if let Err(e) = tokio::spawn(it).await {
        note(
            data_dir,
            &format!("stopped until the host restarts: {e}"),
            &mut String::new(),
        );
    }
}

/// Never ends. Without a config dir there is nothing that could turn it on.
async fn offer(host: Arc<Host>, instance: String) {
    let Some(config_dir) = host.cfg.config_dir.clone() else {
        return std::future::pending().await;
    };
    let offer = Offer {
        host,
        instance,
        config_dir,
    };
    let data_dir = offer.host.cfg.data_dir.clone();
    let mut wait = Duration::from_secs(2);
    let mut said = String::new();
    // One host of this config folder offers: two with one token would replace each other.
    let mut only = None;
    loop {
        let Some(token) = allowed(&offer.config_dir) else {
            note(&data_dir, "off", &mut said);
            tokio::time::sleep(CHECK).await;
            continue;
        };
        if only.is_none() {
            match claim(&offer.config_dir) {
                Ok(held) => only = Some(held),
                Err(why) => {
                    // Hosts of one machine share `panes-link`: the one that offers writes it,
                    // so this one says its wait there only where nothing else is said.
                    let link = std::fs::read_to_string(data_dir.join(LINK));
                    if why != ANOTHER || link.map_or(true, |l| l == "off") {
                        note(&data_dir, &why, &mut said);
                    }
                    tokio::time::sleep(CHECK).await;
                    continue;
                }
            }
        }
        let (why, pause) = match connect(&offer, "/host/panes", &token).await {
            Ok(socket) => {
                note(&data_dir, CONNECTED, &mut said);
                wait = Duration::from_secs(2);
                hold(&offer, socket, &token).await;
                ("the connection to the hub ended".to_string(), wait)
            }
            Err(Error::Http(r)) if r.status() == http::StatusCode::NOT_FOUND => (
                "the hub's agent-fleet is older than this".to_string(),
                NO_SUCH_HUB,
            ),
            Err(Error::Http(r)) if r.status() == http::StatusCode::UNAUTHORIZED => {
                wait = RETRY_MAX;
                (
                    "the hub refused the pane token, or its agent-fleet is older than this"
                        .to_string(),
                    wait,
                )
            }
            Err(e) => {
                let pause = wait;
                wait = (wait * 2).min(RETRY_MAX);
                (format!("cannot reach the hub: {e}"), pause)
            }
        };
        // A change of the setting or of the token ends the pause.
        let was = allowed(&offer.config_dir);
        if was.is_some() {
            note(&data_dir, &why, &mut said);
            let until = tokio::time::Instant::now() + pause;
            while tokio::time::Instant::now() < until && allowed(&offer.config_dir) == was {
                tokio::time::sleep(CHECK).await;
            }
        }
    }
}

const ANOTHER: &str = "another host of this machine shows its panes";

/// The one place among the hosts of this config folder, or why this one does not have it.
fn claim(config_dir: &Path) -> Result<crate::lock::Held, String> {
    match crate::lock::try_lock(&config_dir.join("panes.lock")) {
        Ok(Some(held)) => Ok(held),
        Ok(None) => Err(ANOTHER.into()),
        Err(e) => Err(format!("cannot take the panes lock: {e:#}")),
    }
}

/// Writes how the link stands for `doctor`, and says a change once in the log.
fn note(data_dir: &Path, how: &str, said: &mut String) {
    if said != how {
        let file = data_dir.join(LINK);
        if how != "off" || file.exists() {
            let _ = std::fs::write(&file, how);
        }
        if how != "off" {
            eprintln!("agent-fleet host: panes for the board: {how}");
        }
        *said = how.to_string();
    }
}

async fn connect(offer: &Offer, path: &str, token: &str) -> Result<Socket, Error> {
    let hub = offer.host.client.hub_url().await;
    dial(&format!("{}{path}", hub.replacen("http", "ws", 1)), token).await
}

/// A socket of this host's. No proxy of the environment is used.
async fn dial(url: &str, token: &str) -> Result<Socket, Error> {
    let mut request = url.into_client_request()?;
    let bearer = http::HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|e| Error::Io(std::io::Error::other(e)))?;
    request
        .headers_mut()
        .insert(http::header::AUTHORIZATION, bearer);
    let config = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE));
    let dial = tokio_tungstenite::connect_async_with_config(request, Some(config), true);
    let (socket, _) = tokio::time::timeout(Duration::from_secs(10), dial)
        .await
        .map_err(|_| Error::Io(std::io::ErrorKind::TimedOut.into()))??;
    Ok(socket)
}

/// The control socket's life. Its views end with it: dropping the set ends them.
async fn hold(offer: &Offer, mut control: Socket, token: &str) {
    let mut views = tokio::task::JoinSet::new();
    let mut check = tokio::time::interval(CHECK);
    let mut heard = tokio::time::Instant::now();
    loop {
        tokio::select! {
            said = control.next() => {
                heard = tokio::time::Instant::now();
                match said {
                    Some(Ok(Message::Text(text))) => {
                        while views.try_join_next().is_some() {}
                        if let Ok(open) = serde_json::from_str::<Open>(&text)
                            && views.len() < MAX_VIEWS
                        {
                            views.spawn(view(offer.clone(), open, token.to_string()));
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => break,
                }
            }
            _ = check.tick() => {
                // Turned off, or another token: the views end now, and say so.
                if allowed(&offer.config_dir).as_deref() != Some(token) {
                    let _ = control.close(None).await;
                    while views.join_next().await.is_some() {}
                    break;
                }
                if heard.elapsed() > SILENT {
                    break;
                }
                // Reads what the socket owes the hub's pings.
                let _ = control.flush().await;
            }
        }
    }
}

/// The pane `open` asks for, proved: a seat of the board on this machine, the same life, and a
/// multiplexer that still has this agent in its pane.
async fn prove(offer: &Offer, open: &Open) -> Result<(View, String), String> {
    let view = offer
        .host
        .view()
        .map_err(|_| "this machine cannot read its fleet".to_string())?;
    let state = &view.state;
    if !state.board_seats().contains(&open.agent.as_str()) {
        return Err("it is not the coordinator or a lead that is up".into());
    }
    let agent = state.agents.get(&open.agent).ok_or("no such agent here")?;
    if agent.host != offer.host.cfg.host {
        return Err("it is not an agent of this machine".into());
    }
    if agent.life != open.life {
        return Err("the agent was replaced".into());
    }
    let pane = agent.pane.clone().ok_or("it has no pane")?;
    let (_, session) =
        crate::agent_id::agent_place(&open.agent).ok_or("its id names no session")?;
    let name = crate::agent_id::short(&open.agent);
    let herdr = std::env::var("AGENT_FLEET_HERDR").unwrap_or_else(|_| "herdr".into());
    let orca = std::env::var("AGENT_FLEET_ORCA").unwrap_or_else(|_| crate::mux::ORCA_BIN.into());
    let app = crate::fleet_config::core_socket(&offer.config_dir).map_err(|e| format!("{e:#}"))?;
    let muxes = Muxes {
        herdr: &herdr,
        orca: &orca,
        fleet: Some(&offer.instance),
        app: app.as_deref(),
    };
    let sessions = sessions(&herdr).await;
    let target =
        remote_pane::find(&muxes, session, name, &pane, &sessions, &OrcaPanes::new()).await?;
    target.occupied(Some(name)).await?;
    Ok((target, name.to_string()))
}

async fn send(socket: &mut Socket, text: String) -> Option<()> {
    tokio::time::timeout(STALLED, socket.send(Message::Text(text.into())))
        .await
        .ok()?
        .ok()
}

/// What this side answers to the browser's words: nothing here types.
fn refusal(text: &str) -> Option<String> {
    let v: Value = serde_json::from_str(text).ok()?;
    let mut said = json!({ "type": "refused", "reason": "typing there is not built yet" });
    if !v["n"].is_null() {
        said["n"] = v["n"].clone();
    }
    Some(said.to_string())
}

async fn view(offer: Offer, open: Open, token: String) {
    let path = format!("/host/pane?view={}", open.view);
    let Ok(mut socket) = connect(&offer, &path, &token).await else {
        return;
    };
    let (target, name) = match prove(&offer, &open).await {
        Ok(found) => found,
        Err(why) => {
            let _ = send(&mut socket, gone(&why, true)).await;
            let _ = socket.close(None).await;
            return;
        }
    };
    // For the machine's owner: nobody watches unseen.
    eprintln!(
        "agent-fleet host: a view of {} opened on the board",
        open.agent
    );
    let end = show(&offer, &open, &token, &target, &name, &mut socket).await;
    if let Some((why, is_final)) = end {
        let _ = send(&mut socket, gone(&why, is_final)).await;
    }
    let _ = socket.close(None).await;
    eprintln!("agent-fleet host: the view of {} ended", open.agent);
}

/// Sends the screen until the pane, the permission or the line ends; `Some` is what to say.
async fn show(
    offer: &Offer,
    open: &Open,
    token: &str,
    target: &View,
    name: &str,
    socket: &mut Socket,
) -> Option<(String, bool)> {
    let mut size = match target.size(remote_pane::tty_size).await {
        Ok(s) => s,
        Err(why) => return Some((why, true)),
    };
    let mut check = tokio::time::interval(CHECK);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut heard = tokio::time::Instant::now();
    loop {
        let Some(mut stream) = target.stream(size).await else {
            return Some(("cannot stream the pane".into(), true));
        };
        loop {
            tokio::select! {
                // First, so that after a send that waited it is asked before the next frame.
                biased;
                _ = check.tick() => {
                    if allowed(&offer.config_dir).as_deref() != Some(token) {
                        return Some(("its owner turned it off".into(), true));
                    }
                    if heard.elapsed() > SILENT {
                        return None;
                    }
                    let _ = socket.flush().await;
                    let replaced = offer.host.view().ok().is_some_and(|v| {
                        !v.state.board_seats().contains(&open.agent.as_str())
                            || v.state.agents.get(&open.agent).is_none_or(|a| a.life != open.life)
                    });
                    if replaced {
                        return Some(("the agent is down or was replaced".into(), true));
                    }
                    if let Err(why) = target.occupied(Some(name)).await {
                        return Some((why, true));
                    }
                    match target.size(remote_pane::tty_size).await {
                        Ok(now) if now != size => {
                            size = now;
                            break;
                        }
                        Ok(_) => {}
                        Err(why) => return Some((why, true)),
                    }
                }
                said = stream.next() => match said {
                    Output::Frame(frame) => send(socket, frame).await?,
                    Output::Gone(why) => return Some((why, true)),
                },
                said = socket.next() => {
                    heard = tokio::time::Instant::now();
                    match said {
                        Some(Ok(Message::Text(text))) => {
                            if let Some(refused) = refusal(&text) {
                                send(socket, refused).await?;
                            }
                        }
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return None,
                        Some(Ok(_)) => {}
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_panic_of_the_view_is_said_and_goes_no_further() {
        let dir = tempfile::tempdir().unwrap();
        contained(dir.path(), async { panic!("a fault of the view") }).await;
        let said = std::fs::read_to_string(dir.path().join(LINK)).unwrap();
        assert!(
            said.starts_with("stopped until the host restarts"),
            "{said}"
        );
    }

    #[test]
    fn a_lock_that_cannot_be_made_is_not_another_host() {
        let dir = tempfile::tempdir().unwrap();
        let held = claim(dir.path()).unwrap();
        assert_eq!(claim(dir.path()).err().unwrap(), ANOTHER);
        drop(held);
        // A file where the folder would be.
        std::fs::write(dir.path().join("file"), "").unwrap();
        let why = claim(&dir.path().join("file")).err().unwrap();
        assert!(why.starts_with("cannot take the panes lock"), "{why}");
    }

    #[test]
    fn the_link_is_written_again_after_off_and_on() {
        let dir = tempfile::tempdir().unwrap();
        let mut said = String::new();
        for how in [CONNECTED, "off", CONNECTED] {
            note(dir.path(), how, &mut said);
            assert_eq!(std::fs::read_to_string(dir.path().join(LINK)).unwrap(), how);
        }
    }

    /// By hand, for a hub behind `https`: `AGENT_FLEET_WSS_URL=wss://… cargo test
    /// dials_over_tls -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "needs a TLS server to dial"]
    async fn dials_over_tls() {
        let url = std::env::var("AGENT_FLEET_WSS_URL").unwrap();
        match dial(&url, "not-a-token").await {
            Ok(_) => println!("dialled: a socket"),
            Err(e) => println!("dialled: {e}"),
        }
    }

    #[test]
    fn every_input_is_refused_under_its_number() {
        for input in [
            r#"{"type":"text","text":"rm","n":3}"#,
            r#"{"type":"paste","text":"x","n":3}"#,
            r#"{"type":"key","key":"up","n":3}"#,
            r#"{"type":"send","text":"x","n":3}"#,
            r#"{"type":"fit","cols":80,"rows":24,"n":3}"#,
        ] {
            let said = refusal(input).unwrap();
            assert!(said.contains(r#""type":"refused""#), "{said}");
            assert!(said.contains(r#""n":3"#), "{said}");
        }
    }

    #[test]
    fn nothing_is_offered_until_both_halves_are_there() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(allowed(dir.path()), None);
        let from = dir.path().join("given");
        std::fs::write(&from, "abc\n").unwrap();
        remote_pane::turn(dir.path(), Some(&from)).unwrap();
        assert_eq!(allowed(dir.path()).as_deref(), Some("abc"));
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join(remote_pane::TOKEN))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let data = tempfile::tempdir().unwrap();
        std::fs::write(data.path().join(LINK), CONNECTED).unwrap();
        assert!(remote_pane::missing(dir.path(), data.path()).is_empty());
        std::fs::write(dir.path().join(remote_pane::SETTING), "remote = \"type\"\n").unwrap();
        assert_eq!(allowed(dir.path()).as_deref(), Some("abc"));
        let said = remote_pane::missing(dir.path(), data.path());
        assert!(said[0].contains("a command of its own"), "{said:?}");
        remote_pane::turn(dir.path(), None).unwrap();
        assert_eq!(allowed(dir.path()), None);
    }
}
