//! The app around `agent-fleet-phone` (#1853): its own page to pair and pick a hub, and then
//! the hub's board in the same web view, through the loopback forwarder.
//!
//! The hub's page gets no permission: the one capability is for the app's own page (no `remote`),
//! and Tauri refuses a remote origin every command that no capability names.

mod nav;
mod way;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_fleet_phone::{
    Failure, ForwardError, Forwarder, Hubs, PairError, PairLink, VaultError, platform_entry,
    platform_start_over,
};
use serde::Serialize;
use tauri::webview::PageLoadEvent;
use tauri::{AppHandle, Manager, Runtime, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use url::Url;

use nav::Nav;
use way::{Way, lock, switch};

const HUB_PAGE: &str = include_str!("hub_page.js");
const WINDOW: &str = "main";
/// The clearing of the web view's data is not waited for by the system's own call: this long at
/// least, and then until no launch cookie is left.
const CLEARING: Duration = Duration::from_millis(700);
const LAUNCH_COOKIE: &str = "af_launch_";

#[derive(Default)]
struct App {
    /// One for the app: it keeps two writes of the key store from crossing.
    hubs: Mutex<Option<Arc<Hubs>>>,
    /// The forwarder of the board that was last opened. Held until the next one is made, so its
    /// port is never another's while its page may still be loaded.
    open: tokio::sync::Mutex<Option<Open>>,
    way: Mutex<Way>,
    /// The app's page as the web view first had it.
    home: Mutex<Option<Url>>,
}

struct Open {
    id: String,
    forwarder: Forwarder,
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

/// The person went elsewhere: a board still being opened does not appear.
#[tauri::command]
fn cancel(app: State<'_, App>) {
    lock(&app.way).cancel();
}

/// Drops the forwarder of the hub `id` (of any, for `None`), which holds that hub's key, and
/// what the web view kept. Asked by the app's page, so no board is loaded.
async fn disconnect<R: Runtime>(
    window: &WebviewWindow<R>,
    app: &App,
    id: Option<&str>,
) -> Result<(), Trouble> {
    lock(&app.way).cancel();
    let mut open = app.open.lock().await;
    if id.is_none_or(|id| open.as_ref().is_some_and(|o| o.id == id)) {
        *open = None;
    }
    clear(window).await
}

#[tauri::command]
async fn forget<R: Runtime>(
    window: WebviewWindow<R>,
    app: State<'_, App>,
    id: String,
) -> Result<(), Trouble> {
    // The key first: it goes even if the web view will not be cleared.
    hubs_of(&app)?.forget(&id)?;
    disconnect(&window, &app, Some(&id)).await
}

#[tauri::command]
async fn start_over<R: Runtime>(
    window: WebviewWindow<R>,
    app: State<'_, App>,
) -> Result<(), Trouble> {
    {
        let mut held = lock(&app.hubs);
        *held = None;
        platform_start_over()?;
    }
    disconnect(&window, &app, None).await
}

/// How many launch cookies the web view holds, of every port.
#[tauri::command]
async fn launch_cookies<R: Runtime>(window: WebviewWindow<R>) -> Result<usize, Trouble> {
    count_launch_cookies(&window)
        .await
        .map_err(|_| Trouble::new("other", "the web view's cookies could not be read"))
}

#[cfg(not(target_os = "ios"))]
async fn count_launch_cookies<R: Runtime>(window: &WebviewWindow<R>) -> tauri::Result<usize> {
    // Android gives cookies only for an address.
    #[cfg(target_os = "android")]
    let cookies = window.cookies_for_url(Url::parse("http://127.0.0.1/").expect("an address"))?;
    #[cfg(not(target_os = "android"))]
    let cookies = window.cookies()?;
    Ok(cookies
        .iter()
        .filter(|c| c.name().starts_with(LAUNCH_COOKIE))
        .count())
}

/// Not Tauri's call: on iOS it runs the main run loop inside the event loop's own handler until
/// the cookies come, and an event handled there panics the app. This waits off the main thread.
#[cfg(target_os = "ios")]
async fn count_launch_cookies<R: Runtime>(window: &WebviewWindow<R>) -> tauri::Result<usize> {
    use block2::RcBlock;
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    use std::ffi::{CStr, c_char};

    let (found, finding) = tokio::sync::oneshot::channel();
    window.with_webview(move |webview| {
        let found = Mutex::new(Some(found));
        let done = RcBlock::new(move |all: *mut AnyObject| {
            // SAFETY: `all` is the NSArray of NSHTTPCookie the store hands its block.
            let ours = unsafe {
                let count: usize = msg_send![all, count];
                (0..count)
                    .filter(|&i| {
                        let cookie: *mut AnyObject = msg_send![all, objectAtIndex: i];
                        let name: *mut AnyObject = msg_send![cookie, name];
                        let text: *const c_char = msg_send![name, UTF8String];
                        CStr::from_ptr(text)
                            .to_bytes()
                            .starts_with(LAUNCH_COOKIE.as_bytes())
                    })
                    .count()
            };
            if let Some(found) = lock(&found).take() {
                let _ = found.send(ours);
            }
        });
        // SAFETY: `inner` is the live WKWebView, and this runs on the main thread.
        unsafe {
            let view = webview.inner().cast::<AnyObject>();
            let setup: *mut AnyObject = msg_send![view, configuration];
            let data: *mut AnyObject = msg_send![setup, websiteDataStore];
            let store: *mut AnyObject = msg_send![data, httpCookieStore];
            let _: () = msg_send![store, getAllCookies: &*done];
        }
    })?;
    match tokio::time::timeout(Duration::from_secs(2), finding).await {
        Ok(Ok(ours)) => Ok(ours),
        _ => Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into()),
    }
}

/// Clears the web view's data, and does not call it done while a launch cookie is left.
async fn clear<R: Runtime>(window: &WebviewWindow<R>) -> Result<(), Trouble> {
    let failed = || Trouble::new("other", "the web view was not cleared");
    clear_web_data(window).map_err(|_| failed())?;
    for _ in 0..20 {
        tokio::time::sleep(CLEARING / 4).await;
        if count_launch_cookies(window).await.map_err(|_| failed())? == 0 {
            // Storage has no such sign: give it the whole time.
            tokio::time::sleep(CLEARING).await;
            return Ok(());
        }
    }
    Err(failed())
}

/// Shows the board of the hub `id`.
#[tauri::command]
async fn open<R: Runtime>(
    window: WebviewWindow<R>,
    app: State<'_, App>,
    id: String,
) -> Result<(), Trouble> {
    let hubs = hubs_of(&app)?;
    let none = || Trouble::new("other", "no such hub");
    let probe = async {
        match hubs.probe(&id).await? {
            None => Err(none()),
            Some(Err(why)) => Err(why.into()),
            Some(Ok(())) => Ok(()),
        }
    };
    // The rule of the launch secret (mobile/README.md): the old page is gone, then its port,
    // then what the web view keeps, and only then is there a new secret.
    let name = hubs
        .list()?
        .into_iter()
        .find(|hub| hub.id == id)
        .map(|hub| hub.name.unwrap_or(hub.address));
    let make = async {
        clear(&window).await?;
        let forwarder = match hubs.forward(&id).await {
            Ok(Some(forwarder)) => forwarder,
            Ok(None) => return Err(none()),
            Err(ForwardError::Vault(e)) => return Err(e.into()),
            Err(e) => return Err(Trouble::new("other", e)),
        };
        let origin = forwarder.origin();
        let id = id.clone();
        Ok((Open { id, forwarder }, origin))
    };
    let go = |open: &Open| {
        let failed = || Trouble::new("other", "the board did not open");
        let launch = Url::parse(&open.forwarder.launch_url()).map_err(|_| failed())?;
        window.navigate(launch).map_err(|_| failed())?;
        show_hub(&window, name.as_deref());
        Ok(())
    };
    let stale = Trouble::new("stale", "another call took over");
    switch(&app.way, &app.open, probe, make, go, stale).await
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

/// Puts the strip with the hub's name above the board, or takes it away for `None`. The strip is
/// the system's own view beside the web view: no page draws over it or changes it.
#[cfg(target_os = "android")]
fn show_hub<R: Runtime>(window: &WebviewWindow<R>, name: Option<&str>) {
    let name = name.map(str::to_owned);
    let _ = window.with_webview(move |webview| {
        webview.jni_handle().exec(move |env, activity, _| {
            let shown = (|| -> jni::errors::Result<()> {
                let text = match &name {
                    Some(name) => jni::objects::JObject::from(env.new_string(name)?),
                    None => jni::objects::JObject::null(),
                };
                env.call_method(
                    activity,
                    "showHub",
                    "(Ljava/lang/String;)V",
                    &[(&text).into()],
                )?;
                Ok(())
            })();
            if shown.is_err() {
                let _ = env.exception_clear();
            }
        });
    });
}

#[cfg(target_os = "ios")]
const STRIP_HIGH: f64 = 32.0;

/// The strip of this app's one window. Set and read on the main thread.
#[cfg(target_os = "ios")]
#[derive(Clone, Copy)]
struct Strip {
    /// The UILabel and its height constraint, both held by the view hierarchy.
    label: *mut objc2::runtime::AnyObject,
    height: *mut objc2::runtime::AnyObject,
    named: bool,
    /// While one types the strip goes: every line counts.
    keyboard: bool,
}

#[cfg(target_os = "ios")]
thread_local! {
    static STRIP: std::cell::Cell<Option<Strip>> = const { std::cell::Cell::new(None) };
}

#[cfg(target_os = "ios")]
fn change_strip(change: impl FnOnce(&mut Strip)) {
    use objc2::msg_send;

    let Some(mut strip) = STRIP.get() else {
        return;
    };
    change(&mut strip);
    STRIP.set(Some(strip));
    let shown = strip.named && !strip.keyboard;
    // SAFETY: the pointers are the live views of `Strip`, used on the main thread.
    unsafe {
        let _: () = msg_send![strip.label, setHidden: !shown];
        let _: () = msg_send![strip.height, setConstant: if shown { STRIP_HIGH } else { 0.0 }];
    }
}

#[cfg(target_os = "ios")]
fn show_hub<R: Runtime>(window: &WebviewWindow<R>, name: Option<&str>) {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};

    let name = name.and_then(|name| std::ffi::CString::new(name).ok());
    // For the main thread, where `with_webview` runs.
    let _ = window.with_webview(move |_| {
        if let (Some(name), Some(strip)) = (&name, STRIP.get()) {
            // SAFETY: the label is live, and this is the main thread.
            unsafe {
                let text: *mut AnyObject =
                    msg_send![class!(NSString), stringWithUTF8String: name.as_ptr()];
                let _: () = msg_send![strip.label, setText: text];
            }
        }
        change_strip(|strip| strip.named = name.is_some());
    });
}

/// Tells the strip when the keyboard comes and goes.
#[cfg(target_os = "ios")]
fn watch_keyboard() {
    use block2::RcBlock;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};

    for (event, up) in [
        (c"UIKeyboardWillShowNotification", true),
        (c"UIKeyboardWillHideNotification", false),
    ] {
        let heard =
            RcBlock::new(move |_: *mut AnyObject| change_strip(|strip| strip.keyboard = up));
        // SAFETY: NSNotificationCenter copies the block and keeps the observer it returns; on the
        // main queue the block runs on the main thread.
        unsafe {
            let name: *mut AnyObject =
                msg_send![class!(NSString), stringWithUTF8String: event.as_ptr()];
            let center: *mut AnyObject = msg_send![class!(NSNotificationCenter), defaultCenter];
            let queue: *mut AnyObject = msg_send![class!(NSOperationQueue), mainQueue];
            let _: *mut AnyObject = msg_send![
                center,
                addObserverForName: name,
                object: std::ptr::null_mut::<AnyObject>(),
                queue: queue,
                usingBlock: &*heard
            ];
        }
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn show_hub<R: Runtime>(_window: &WebviewWindow<R>, _name: Option<&str>) {}

/// The board does not inset itself from the status bar and the home indicator, so the web view
/// is laid out between them, under the strip. (`MainActivity.kt` does the same on Android.)
#[cfg(target_os = "ios")]
fn keep_inside_safe_area<R: Runtime>(window: &WebviewWindow<R>) -> tauri::Result<()> {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};

    macro_rules! pin {
        ($view:ident, $anchor:ident, $to:ident, $theirs:ident) => {{
            let mine: *mut AnyObject = msg_send![$view, $anchor];
            let theirs: *mut AnyObject = msg_send![$to, $theirs];
            let held: *mut AnyObject = msg_send![mine, constraintEqualToAnchor: theirs];
            let _: () = msg_send![held, setActive: true];
        }};
    }
    window.with_webview(|webview| {
        // SAFETY: `inner` is the live WKWebView, and this runs on the main thread; every message
        // is one of UIView, UILabel, UIFont, UILayoutGuide, NSLayoutAnchor or NSLayoutConstraint.
        unsafe {
            let view = webview.inner().cast::<AnyObject>();
            let parent: *mut AnyObject = msg_send![view, superview];
            if parent.is_null() {
                return;
            }
            let color: *mut AnyObject = msg_send![class!(UIColor), systemBackgroundColor];
            let _: () = msg_send![parent, setBackgroundColor: color];
            let label: Retained<AnyObject> = msg_send![class!(UILabel), new];
            let font: *mut AnyObject =
                msg_send![class!(UIFont), monospacedSystemFontOfSize: 13.0f64, weight: 0.4f64];
            let _: () = msg_send![&*label, setFont: font];
            // NSTextAlignmentCenter.
            let _: () = msg_send![&*label, setTextAlignment: 1isize];
            // The system's colours follow light and dark by themselves.
            let ink: *mut AnyObject = msg_send![class!(UIColor), labelColor];
            let _: () = msg_send![&*label, setTextColor: ink];
            let paper: *mut AnyObject = msg_send![class!(UIColor), secondarySystemBackgroundColor];
            let _: () = msg_send![&*label, setBackgroundColor: paper];
            let _: () = msg_send![&*label, setHidden: true];
            let _: () = msg_send![parent, addSubview: &*label];
            let strip = Retained::as_ptr(&label).cast_mut();
            let _: () = msg_send![view, setTranslatesAutoresizingMaskIntoConstraints: false];
            let _: () = msg_send![strip, setTranslatesAutoresizingMaskIntoConstraints: false];
            let guide: *mut AnyObject = msg_send![parent, safeAreaLayoutGuide];
            pin!(strip, topAnchor, guide, topAnchor);
            pin!(strip, leadingAnchor, guide, leadingAnchor);
            pin!(strip, trailingAnchor, guide, trailingAnchor);
            let mine: *mut AnyObject = msg_send![strip, heightAnchor];
            let height: *mut AnyObject = msg_send![mine, constraintEqualToConstant: 0.0f64];
            let _: () = msg_send![height, setActive: true];
            STRIP.set(Some(Strip {
                label: strip,
                height,
                named: false,
                keyboard: false,
            }));
            watch_keyboard();
            pin!(view, topAnchor, strip, bottomAnchor);
            pin!(view, bottomAnchor, guide, bottomAnchor);
            pin!(view, leadingAnchor, guide, leadingAnchor);
            pin!(view, trailingAnchor, guide, trailingAnchor);
        }
    })
}

/// Leaves the board for the app's page. `then` is the part after `#`.
fn go_home<R: Runtime>(app: &AppHandle<R>, then: &str) {
    let Some(window) = app.get_webview_window(WINDOW) else {
        return;
    };
    let state = app.state::<App>();
    lock(&state.way).leave();
    show_hub(&window, None);
    let home = lock(&state.home).clone();
    if let Some(mut home) = home {
        home.set_fragment(Some(then));
        let _ = window.navigate(home);
    }
}

/// Back in the foreground. The system may have taken a suspended app's port away: then the
/// board is opened again, through the app's page.
async fn resumed<R: Runtime>(app: AppHandle<R>) {
    let state = app.state::<App>();
    let open = state.open.lock().await;
    let Some(open) = &*open else { return };
    let on_board = lock(&state.way).board().is_some();
    if on_board && !open.forwarder.alive().await {
        go_home(&app, &format!("open={}", open.id));
    }
}

/// For the device tests, in a debug build: the board asks for its forwarder's listener to be
/// lost, as a suspension can lose it.
#[cfg(debug_assertions)]
const LOSE_PORT: &str = "/__app/debug/lose-port";

fn navigation<R: Runtime>(app: &AppHandle<R>, url: &Url) -> bool {
    let state = app.state::<App>();
    let mut home = lock(&state.home);
    if home.is_none() && nav::is_app_page(url) {
        *home = Some(url.clone());
    }
    drop(home);
    let verdict = {
        let way = lock(&state.way);
        nav::judge(url, way.board().is_none(), way.board())
    };
    #[cfg(debug_assertions)]
    if verdict == Nav::Go && url.path() == LOSE_PORT {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            if let Some(open) = &*app.state::<App>().open.lock().await {
                open.forwarder.lose_port();
            }
        });
        return false;
    }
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
        .manage(App::default())
        .invoke_handler(tauri::generate_handler![
            hubs,
            read_link,
            pair,
            forget,
            start_over,
            open,
            cancel,
            launch_cookies
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            let window =
                WebviewWindowBuilder::new(app, WINDOW, WebviewUrl::App("index.html".into()))
                    .initialization_script(HUB_PAGE)
                    .on_navigation(move |url| navigation(&handle, url))
                    // The app's page can come back without the app asking (Android's "back"):
                    // then no board is loaded any more.
                    .on_page_load(|window, load| {
                        let state = window.state::<App>();
                        if load.event() == PageLoadEvent::Started && nav::is_app_page(load.url()) {
                            if lock(&state.way).board().is_some() {
                                lock(&state.way).leave();
                            }
                            show_hub(&window, None);
                        }
                    })
                    .build()?;
            #[cfg(target_os = "ios")]
            keep_inside_safe_area(&window)?;
            // Where a web view asks nothing about its first page.
            if let Ok(url) = window.url()
                && nav::is_app_page(&url)
            {
                lock(&app.state::<App>().home).get_or_insert(url);
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("the app could not start");
    built.run(|app, event| {
        // The window's event, not `RunEvent::Resumed`, which a phone's return does not send.
        #[cfg(mobile)]
        if matches!(
            event,
            tauri::RunEvent::WindowEvent {
                event: tauri::WindowEvent::Resumed,
                ..
            }
        ) {
            let app = app.clone();
            tauri::async_runtime::spawn(resumed(app));
        }
        #[cfg(not(mobile))]
        let _ = (app, event, resumed::<tauri::Wry>);
    });
}

#[cfg(test)]
mod tests;
