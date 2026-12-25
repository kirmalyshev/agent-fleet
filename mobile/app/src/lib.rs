//! The app around `agent-fleet-phone` (#1853): its own page to pair and pick a hub, and then
//! the hub's board in the same web view, through the loopback forwarder.
//!
//! The hub's page gets no permission: the one capability is for the app's own page (no `remote`),
//! and Tauri refuses a remote origin every command that no capability names.

mod nav;

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use agent_fleet_phone::{
    Failure, ForwardError, Forwarder, Hubs, PairError, PairLink, VaultError, platform_entry,
    platform_start_over,
};
use serde::Serialize;
use tauri::{AppHandle, Manager, Runtime, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use url::Url;

use nav::Nav;

const HUB_PAGE: &str = include_str!("hub_page.js");
const WINDOW: &str = "main";
/// The clearing of the web view's data is not waited for by the system's own call.
const CLEARING: Duration = Duration::from_millis(700);

#[derive(Default)]
struct App {
    /// One for the app: it keeps two writes of the key store from crossing.
    hubs: Mutex<Option<Arc<Hubs>>>,
    /// The forwarder of the board that was last opened. Held until the next one is made, so its
    /// port is never another's while its page may still be loaded.
    open: tokio::sync::Mutex<Option<Open>>,
    way: Mutex<Way>,
}

struct Open {
    id: String,
    forwarder: Forwarder,
}

/// Where the web view is meant to be.
#[derive(Default)]
struct Way {
    /// The app's page as the web view first had it.
    home: Option<Url>,
    wants_app_page: bool,
    hub: Option<String>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the app's page is told went wrong.
#[derive(Debug, Serialize)]
struct Trouble {
    kind: &'static str,
    message: String,
}

impl Trouble {
    fn new(kind: &'static str, message: impl ToString) -> Self {
        Self {
            kind,
            message: message.to_string(),
        }
    }
}

impl From<VaultError> for Trouble {
    fn from(e: VaultError) -> Self {
        let kind = match e {
            VaultError::Damaged => "damaged",
            _ => "other",
        };
        Trouble::new(kind, e)
    }
}

impl From<Failure> for Trouble {
    fn from(e: Failure) -> Self {
        let kind = match e {
            Failure::Unreachable => "unreachable",
            Failure::NotThisHub => "not-this-hub",
            Failure::Refused => "refused",
        };
        Trouble::new(kind, e)
    }
}

#[derive(Serialize)]
struct HubView {
    id: String,
    address: String,
    name: Option<String>,
}

impl From<agent_fleet_phone::Hub> for HubView {
    fn from(hub: agent_fleet_phone::Hub) -> Self {
        Self {
            id: hub.id,
            address: hub.address,
            name: hub.name,
        }
    }
}

fn hubs_of(app: &App) -> Result<Arc<Hubs>, Trouble> {
    let mut held = lock(&app.hubs);
    if let Some(hubs) = &*held {
        return Ok(hubs.clone());
    }
    let hubs = Arc::new(Hubs::new(platform_entry()?));
    *held = Some(hubs.clone());
    Ok(hubs)
}

fn read(link: &str) -> Result<PairLink, Trouble> {
    link.parse()
        .map_err(|e: agent_fleet_phone::LinkError| Trouble::new("link", e))
}

#[tauri::command]
fn hubs(app: State<'_, App>) -> Result<Vec<HubView>, Trouble> {
    let list = hubs_of(&app)?.list()?;
    Ok(list.into_iter().map(HubView::from).collect())
}

/// What a link would pair with, for the person to see first. Nothing is sent.
#[tauri::command]
fn read_link(link: String) -> Result<HubView, Trouble> {
    let link = read(&link)?;
    Ok(HubView {
        id: String::new(),
        address: link.address().to_owned(),
        name: link.name().map(str::to_owned),
    })
}

#[tauri::command]
async fn pair(app: State<'_, App>, link: String, device: String) -> Result<HubView, Trouble> {
    let link = read(&link)?;
    let paired = hubs_of(&app)?.pair(&link, &device).await;
    paired.map(HubView::from).map_err(|e| match e {
        PairError::Hub(why) => why.into(),
        PairError::Vault(why) => why.into(),
        other => Trouble::new("other", other),
    })
}

#[tauri::command]
fn forget(app: State<'_, App>, id: String) -> Result<(), Trouble> {
    hubs_of(&app)?.forget(&id)?;
    Ok(())
}

#[tauri::command]
fn start_over(app: State<'_, App>) -> Result<(), Trouble> {
    let mut held = lock(&app.hubs);
    *held = None;
    platform_start_over()?;
    Ok(())
}

/// Shows the board of the hub `id`. Asked by the app's page, so no hub's page is loaded now.
#[tauri::command]
async fn open<R: Runtime>(
    window: WebviewWindow<R>,
    app: State<'_, App>,
    id: String,
) -> Result<(), Trouble> {
    let hubs = hubs_of(&app)?;
    let mut open = app.open.lock().await;
    match hubs.probe(&id).await? {
        None => return Err(Trouble::new("other", "no such hub")),
        Some(Err(why)) => return Err(why.into()),
        Some(Ok(())) => {}
    }
    // The rule of the launch secret (mobile/README.md): the old page is gone, then its port,
    // then what the web view keeps, and only then is there a new secret.
    lock(&app.way).hub = None;
    *open = None;
    clear_web_data(&window).map_err(|_| Trouble::new("other", "the web view was not cleared"))?;
    tokio::time::sleep(CLEARING).await;
    let forwarder = match hubs.forward(&id).await {
        Ok(Some(forwarder)) => forwarder,
        Ok(None) => return Err(Trouble::new("other", "no such hub")),
        Err(ForwardError::Vault(e)) => return Err(e.into()),
        Err(e) => return Err(Trouble::new("other", e)),
    };
    let launch = Url::parse(&forwarder.launch_url())
        .map_err(|_| Trouble::new("other", "no launch address"))?;
    {
        let mut way = lock(&app.way);
        way.hub = Some(forwarder.origin());
        way.wants_app_page = false;
    }
    *open = Some(Open { id, forwarder });
    window
        .navigate(launch)
        .map_err(|_| Trouble::new("other", "the board did not open"))
}

/// Cookies, storage and caches of every hub page before this one.
fn clear_web_data<R: Runtime>(window: &WebviewWindow<R>) -> tauri::Result<()> {
    window.clear_all_browsing_data()?;
    // Android's call above leaves cookies and web storage.
    #[cfg(target_os = "android")]
    window.with_webview(|webview| {
        webview.jni_handle().exec(|env, _, _| {
            let cleared = (|| -> jni::errors::Result<()> {
                let cookies = env
                    .call_static_method(
                        "android/webkit/CookieManager",
                        "getInstance",
                        "()Landroid/webkit/CookieManager;",
                        &[],
                    )?
                    .l()?;
                env.call_method(
                    &cookies,
                    "removeAllCookies",
                    "(Landroid/webkit/ValueCallback;)V",
                    &[(&jni::objects::JObject::null()).into()],
                )?;
                let storage = env
                    .call_static_method(
                        "android/webkit/WebStorage",
                        "getInstance",
                        "()Landroid/webkit/WebStorage;",
                        &[],
                    )?
                    .l()?;
                env.call_method(&storage, "deleteAllData", "()V", &[])?;
                Ok(())
            })();
            if cleared.is_err() {
                let _ = env.exception_clear();
            }
        });
    })?;
    Ok(())
}

/// The board does not inset itself from the status bar and the home indicator, so the web view
/// is laid out between them. (`MainActivity.kt` does the same on Android.)
#[cfg(target_os = "ios")]
fn keep_inside_safe_area<R: Runtime>(window: &WebviewWindow<R>) -> tauri::Result<()> {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};

    macro_rules! pin {
        ($view:ident, $guide:ident, $anchor:ident) => {{
            let mine: *mut AnyObject = msg_send![$view, $anchor];
            let theirs: *mut AnyObject = msg_send![$guide, $anchor];
            let held: *mut AnyObject = msg_send![mine, constraintEqualToAnchor: theirs];
            let _: () = msg_send![held, setActive: true];
        }};
    }
    window.with_webview(|webview| {
        // SAFETY: `inner` is the live WKWebView, and this runs on the main thread; every message
        // is one of UIView, UILayoutGuide, NSLayoutAnchor or NSLayoutConstraint.
        unsafe {
            let view = webview.inner().cast::<AnyObject>();
            let parent: *mut AnyObject = msg_send![view, superview];
            if parent.is_null() {
                return;
            }
            let color: *mut AnyObject = msg_send![class!(UIColor), systemBackgroundColor];
            let _: () = msg_send![parent, setBackgroundColor: color];
            let _: () = msg_send![view, setTranslatesAutoresizingMaskIntoConstraints: false];
            let guide: *mut AnyObject = msg_send![parent, safeAreaLayoutGuide];
            pin!(view, guide, topAnchor);
            pin!(view, guide, bottomAnchor);
            pin!(view, guide, leadingAnchor);
            pin!(view, guide, trailingAnchor);
        }
    })
}

/// Leaves the board for the app's page. `then` is the part after `#`.
fn go_home<R: Runtime>(app: &AppHandle<R>, then: &str) {
    let Some(window) = app.get_webview_window(WINDOW) else {
        return;
    };
    let state = app.state::<App>();
    let home = {
        let mut way = lock(&state.way);
        way.wants_app_page = true;
        way.hub = None;
        way.home.clone()
    };
    if let Some(mut home) = home {
        home.set_fragment(Some(then));
        let _ = window.navigate(home);
    }
}

/// After a suspension: a forwarder the system took the port from is replaced.
async fn resumed<R: Runtime>(app: AppHandle<R>) {
    let state = app.state::<App>();
    let open = state.open.lock().await;
    let Some(open) = &*open else { return };
    let on_board = lock(&state.way).hub.is_some();
    if on_board && !open.forwarder.alive().await {
        go_home(&app, &format!("open={}", open.id));
    }
}

fn navigation<R: Runtime>(app: &AppHandle<R>, url: &Url) -> bool {
    let state = app.state::<App>();
    let verdict = {
        let mut way = lock(&state.way);
        if way.home.is_none() && nav::is_app_page(url) {
            way.home = Some(url.clone());
        }
        nav::judge(url, way.wants_app_page, way.hub.as_deref())
    };
    match verdict {
        Nav::Go => true,
        Nav::Refuse => false,
        Nav::ShowHubs => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move { go_home(&app, "hubs") });
            false
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    #[cfg(mobile)]
    let builder = builder.plugin(tauri_plugin_barcode_scanner::init());
    let built = builder
        .manage(App {
            way: Mutex::new(Way {
                wants_app_page: true,
                ..Way::default()
            }),
            ..App::default()
        })
        .invoke_handler(tauri::generate_handler![
            hubs, read_link, pair, forget, start_over, open
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            let window =
                WebviewWindowBuilder::new(app, WINDOW, WebviewUrl::App("index.html".into()))
                    .initialization_script(HUB_PAGE)
                    .on_navigation(move |url| navigation(&handle, url))
                    .build()?;
            #[cfg(target_os = "ios")]
            keep_inside_safe_area(&window)?;
            // Where a web view asks nothing about its first page.
            if let Ok(url) = window.url()
                && nav::is_app_page(&url)
            {
                lock(&app.state::<App>().way).home.get_or_insert(url);
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("the app could not start");
    built.run(|app, event| {
        #[cfg(mobile)]
        if matches!(event, tauri::RunEvent::Resumed) {
            let app = app.clone();
            tauri::async_runtime::spawn(resumed(app));
        }
        #[cfg(not(mobile))]
        let _ = (app, event, resumed::<tauri::Wry>);
    });
}

#[cfg(test)]
mod tests;
