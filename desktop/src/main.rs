//! The board as a desktop app (#1845): the connect screen, then the hub's own page. That page
//! gets no access to the app: it can call none of the commands here.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod connection;
mod local;
mod setup;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use connection::{Link, Saved, Wanted};
use serde::Serialize;
use tauri::menu::{Menu, MenuItem, Submenu};
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Manager, RunEvent, State, Url, WebviewUrl, WebviewWindowBuilder};

/// What a person reads, written in the file `name` alone. `productName` stays `agent-fleet`: it names the .app, the packages and the
/// Windows install folder, and another one would put a second app beside the installed one.
const NAME: &str = include_str!("../name").trim_ascii();
const ANSWER_WITHIN: Duration = Duration::from_secs(5);
/// How long ssh may take to open the tunnel.
const TUNNEL_WITHIN: Duration = Duration::from_secs(30);

#[derive(Default)]
struct App {
    link: Mutex<Link<Child>>,
    /// The hub the window may show.
    hub: Mutex<Option<Url>>,
    /// The app's own page: the connect screen, to go back to.
    home: Mutex<Option<Url>>,
    /// Why the window is back on the connect screen.
    said: Mutex<Option<String>>,
    /// Whether the saved connection was tried in this run.
    tried: Mutex<bool>,
}

#[derive(Serialize)]
struct Screen {
    address: String,
    ssh: String,
    error: Option<String>,
    /// Connect at once: the app has just started and knows where to.
    auto: bool,
    /// Whether this system can run a fleet of its own.
    can_run: bool,
}

fn file(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    Ok(dir.join("connection.json"))
}

/// Where the app notes the agent-fleet it installed.
fn record(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(file(app)?.with_file_name("installed.json"))
}

fn load(app: &AppHandle) -> Saved {
    file(app)
        .ok()
        .and_then(|f| std::fs::read(f).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save(app: &AppHandle, saved: &Saved) -> Result<(), String> {
    let file = file(app)?;
    let dir = file.parent().ok_or("no config folder")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let json = serde_json::to_vec_pretty(saved).map_err(|e| e.to_string())?;
    std::fs::write(&file, json).map_err(|e| format!("{}: {e}", file.display()))
}

#[tauri::command]
fn screen(app: AppHandle, state: State<'_, Arc<App>>) -> Screen {
    let saved = load(&app);
    let error = state.said.lock().unwrap().take();
    let first = !std::mem::replace(&mut *state.tried.lock().unwrap(), true);
    Screen {
        auto: first && error.is_none() && !saved.address.is_empty(),
        address: saved.address,
        ssh: saved.ssh,
        error,
        can_run: cfg!(any(target_os = "linux", target_os = "macos")),
    }
}

fn end(tunnel: Option<Child>) {
    if let Some(mut ssh) = tunnel {
        // An exited one only needs the wait.
        let _ = ssh.kill();
        let _ = ssh.wait();
    }
}

/// Whether a board answers at the address. An https one is only reached: the app has no TLS of
/// its own to read it with.
fn answers(wanted: &Wanted) -> Result<(), String> {
    let (host, port) = (wanted.host().trim_matches(['[', ']']), wanted.port());
    let at = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("{host}: {e}"))?;
    let mut stream = at
        .filter_map(|a| TcpStream::connect_timeout(&a, ANSWER_WITHIN).ok())
        .next()
        .ok_or(format!("Nothing answers at {host}:{port}."))?;
    if wanted.page.scheme() == "https" {
        return Ok(());
    }
    let no = format!("What answers at {host}:{port} is not an agent-fleet hub.");
    stream
        .set_read_timeout(Some(ANSWER_WITHIN))
        .map_err(|e| e.to_string())?;
    write!(
        stream,
        "GET / HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n"
    )
    .map_err(|_| no.clone())?;
    let mut head = Vec::new();
    let mut chunk = [0; 8192];
    // The title stands in the first few KB of the page.
    while head.len() < 64 * 1024 {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => head.extend_from_slice(&chunk[..n]),
        }
        if connection::is_board(&String::from_utf8_lossy(&head)) {
            return Ok(());
        }
    }
    Err(no)
}

/// Starts ssh for `attempt`, which holds it from then on, and waits until the forwarded port
/// takes a connection. `false`: a newer attempt took over, and has ended this one's ssh.
fn open_tunnel(
    link: &Mutex<Link<Child>>,
    attempt: u64,
    destination: &str,
    port: u16,
) -> Result<bool, String> {
    // Taken by another program, the port would answer in the tunnel's place.
    TcpListener::bind(("127.0.0.1", port))
        .map_err(|_| format!("Port {port} is in use on this computer."))?;
    let mut command = setup::command("ssh");
    command
        .args(connection::ssh_args(destination, port))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // A window's program gets a console window for each console program unless told not to.
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    // Under the lock from the check to the hold: a newer attempt finds no ssh it cannot end.
    let mut held = link.lock().unwrap();
    if !held.is_connecting(attempt) {
        return Ok(false);
    }
    let mut ssh = command
        .spawn()
        .map_err(|e| format!("ssh did not start: {e}"))?;
    // Read for as long as ssh runs: a full pipe would stop it.
    let said = Arc::new(Mutex::new(String::new()));
    let (into, mut from) = (said.clone(), ssh.stderr.take().ok_or("no stderr")?);
    let reader = std::thread::spawn(move || {
        let mut chunk = [0; 1024];
        while let Ok(n @ 1..) = from.read(&mut chunk) {
            let mut said = into.lock().unwrap();
            said.push_str(&String::from_utf8_lossy(&chunk[..n]));
            let over = said.len().saturating_sub(2000);
            let cut = (over..=said.len()).find(|i| said.is_char_boundary(*i));
            said.drain(..cut.unwrap_or(0));
        }
    });
    if let Err(ssh) = held.hold(attempt, ssh) {
        end(Some(ssh));
        return Ok(false);
    }
    drop(held);
    let until = Instant::now() + TUNNEL_WITHIN;
    while Instant::now() < until {
        {
            let mut held = link.lock().unwrap();
            let Some(ssh) = held.tunnel(attempt) else {
                return Ok(false);
            };
            if !matches!(ssh.try_wait(), Ok(None)) {
                let tunnel = held.failed(attempt);
                drop(held);
                end(tunnel);
                let _ = reader.join();
                let why = said.lock().unwrap().trim().to_string();
                return Err(format!("ssh to {destination} ended: {why}"));
            }
        }
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let tunnel = link.lock().unwrap().failed(attempt);
    end(tunnel);
    Err(format!("ssh to {destination} opened no tunnel in 30 s."))
}

/// Ends the connection and goes back to the connect screen.
fn leave(app: &AppHandle) {
    let tunnel = app.state::<Arc<App>>().link.lock().unwrap().close();
    end(tunnel);
    back(app, None);
}

/// Shows the connect screen, saying why.
fn back(app: &AppHandle, why: Option<String>) {
    let state = app.state::<Arc<App>>();
    *state.hub.lock().unwrap() = None;
    *state.said.lock().unwrap() = why;
    let home = state.home.lock().unwrap().clone();
    if let (Some(window), Some(home)) = (app.get_webview_window("main"), home)
        && let Err(e) = window.navigate(home)
    {
        eprintln!("agent-fleet: {e}");
    }
}

/// Ends the connection when its tunnel does.
fn watch(app: AppHandle, attempt: u64) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let state = app.state::<Arc<App>>();
            let mut link = state.link.lock().unwrap();
            let Some(ssh) = link.tunnel(attempt) else {
                return;
            };
            if !matches!(ssh.try_wait(), Ok(None)) {
                // Under the same lock: a newer attempt is never the one closed.
                let tunnel = link.close();
                drop(link);
                end(tunnel);
                return back(&app, Some("The ssh tunnel closed.".into()));
            }
        }
    });
}

#[tauri::command(async)]
fn connect(
    app: AppHandle,
    state: State<'_, Arc<App>>,
    address: String,
    ssh: String,
) -> Result<(), String> {
    let wanted = connection::parse(&address, &ssh)?;
    // Only the app's own page can call this, so what the window shows now is that page. Read
    // here and not at the first load: a webview may show `about:blank` before it.
    let window = app.get_webview_window("main").ok_or("no window")?;
    let shown = window.url().map_err(|e| e.to_string())?;
    state.home.lock().unwrap().get_or_insert(shown);
    let (attempt, old) = state.link.lock().unwrap().start();
    end(old);
    if let Some(destination) = &wanted.ssh
        && !open_tunnel(&state.link, attempt, destination, wanted.port())?
    {
        return Ok(());
    }
    if let Err(e) = answers(&wanted) {
        let tunnel = state.link.lock().unwrap().failed(attempt);
        end(tunnel);
        return Err(e);
    }
    let tunneled = wanted.ssh.is_some();
    if !state.link.lock().unwrap().opened(attempt) {
        // A later attempt took over, and has ended this one's tunnel.
        return Ok(());
    }
    // Only the next start misses it: this connection stands.
    if let Err(e) = save(&app, &wanted.saved()) {
        eprintln!("agent-fleet: the connection was not saved: {e}");
    }
    *state.hub.lock().unwrap() = Some(wanted.page.clone());
    window.navigate(wanted.page).map_err(|e| e.to_string())?;
    if tunneled {
        watch(app.clone(), attempt);
    }
    Ok(())
}

/// This computer's own hub.
fn local_hub() -> Result<Wanted, String> {
    connection::parse(&format!("127.0.0.1:{}", local::PORT), "")
}

fn local_plan() -> Result<(local::Facts, local::Plan), String> {
    let facts = setup::facts(answers(&local_hub()?).is_ok())?;
    let plan = local::plan(&facts)?;
    Ok((facts, plan))
}

/// What one yes would do, for the person to read.
#[tauri::command(async)]
fn plan_local() -> Result<Vec<String>, String> {
    local_plan().map(|(_, plan)| local::words(&plan))
}

/// Starts this computer's fleet, or finds it running, and shows its board.
#[tauri::command(async)]
fn start_local(app: AppHandle, state: State<'_, Arc<App>>) -> Result<(), String> {
    // Read again: the computer may have changed since the person was asked.
    let (facts, plan) = local_plan()?;
    if let local::Plan::Start(start) = &plan {
        let hub = local_hub()?;
        setup::start(&facts, start, || answers(&hub).is_ok())?;
        // Noted when it came with the app, so that an update of the app reaches it.
        if (start.copy_from.is_some()
            || facts
                .carried
                .as_ref()
                .is_some_and(|c| setup::same(c, &start.binary)))
            && let Err(e) = record(&app).and_then(|r| setup::remember(&r, &start.binary))
        {
            eprintln!("agent-fleet: the installed agent-fleet was not noted: {e}");
        }
    }
    let token = setup::token(&facts.data).map(|t| format!("/#token={t}"));
    let address = format!("127.0.0.1:{}{}", local::PORT, token.unwrap_or_default());
    connect(app, state, address, String::new())
}

/// Hands a link to the system's browser. Web addresses only.
fn open_outside(url: &Url) {
    if !matches!(url.scheme(), "http" | "https") {
        return;
    }
    let mut cmd = if cfg!(target_os = "macos") {
        setup::command("open")
    } else if cfg!(windows) {
        let mut c = setup::command("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    } else {
        setup::command("xdg-open")
    };
    match cmd.arg(url.as_str()).spawn() {
        // Waited for, so that it leaves no zombie.
        Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
        Err(e) => eprintln!("agent-fleet: could not open the browser: {e}"),
    }
}

/// On macOS the system's menu stays, with its Edit entries on ⌘. Elsewhere the menu has one
/// entry and no shortcut: Ctrl+C, Ctrl+W and the rest belong to the terminal in the page.
fn menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let change = MenuItem::with_id(app, "change", "Change connection…", true, None::<&str>)?;
    let fleet = Submenu::with_items(app, "Fleet", true, &[&change])?;
    let menu = if cfg!(target_os = "macos") {
        Menu::default(app)?
    } else {
        Menu::new(app)?
    };
    menu.append(&fleet)?;
    Ok(menu)
}

fn main() {
    let mut context = tauri::generate_context!();
    // The macOS menu and its About read this name.
    if cfg!(target_os = "macos") {
        context.package_info_mut().name = NAME.into();
    }
    let app = tauri::Builder::default()
        .manage(Arc::new(App::default()))
        .invoke_handler(tauri::generate_handler![
            screen,
            connect,
            plan_local,
            start_local
        ])
        .menu(menu)
        .on_menu_event(|app, event| {
            if event.id() == "change" {
                leave(app);
            }
        })
        .setup(|app| {
            let state = app.state::<Arc<App>>().inner().clone();
            let may = state.clone();
            WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
                .title(NAME)
                .inner_size(1280.0, 800.0)
                // The board takes dropped files itself.
                .disable_drag_drop_handler()
                .on_navigation(move |url| {
                    // With nothing connected yet there is nothing to guard: only the app's
                    // own page has been shown.
                    let stays = may.home.lock().unwrap().as_ref().is_none_or(|home| {
                        connection::stays(url, home, may.hub.lock().unwrap().as_ref())
                    });
                    if !stays {
                        open_outside(url);
                    }
                    stays
                })
                .on_new_window(|url, _| {
                    open_outside(&url);
                    NewWindowResponse::Deny
                })
                .build()?;
            // The app's own copy of agent-fleet follows the app. Off the window's way.
            if let Ok(record) = record(app.handle()) {
                std::thread::spawn(move || {
                    if let Err(e) = setup::upgrade(&record) {
                        eprintln!("agent-fleet: its agent-fleet was not updated: {e}");
                    }
                });
            }
            Ok(())
        })
        .build(context)
        .expect("the app could not start");
    app.run(|app, event| {
        if let RunEvent::Exit = event {
            let tunnel = app.state::<Arc<App>>().link.lock().unwrap().close();
            end(tunnel);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::NAME;

    #[test]
    fn the_shown_name_changes_and_the_installed_app_stays_the_same_one() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(conf["productName"], "agent-fleet");
        assert_eq!(conf["identifier"], "io.github.kirmalyshev.agent-fleet");
        let named = |text: &str, line: String| assert!(text.contains(&line), "{line}");
        named(
            include_str!("../generated/agent-fleet.desktop"),
            format!("\nName={NAME}\n"),
        );
        let strings = include_str!("../generated/InfoPlist.strings");
        named(strings, format!("CFBundleDisplayName = \"{NAME}\";"));
        named(strings, format!("CFBundleName = \"{NAME}\";"));
    }
}
