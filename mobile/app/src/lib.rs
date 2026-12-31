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
    Failure, ForwardError, Forwarder, Hubs, PairError, PairLink, VaultError, Watch, platform_entry,
    platform_start_over,
};
use serde::Serialize;
use tauri::webview::PageLoadEvent;
use tauri::{AppHandle, Manager, Runtime, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use url::Url;

use nav::Nav;
use way::{Turn, Way, lock, switch, unless_left};

const HUB_PAGE: &str = include_str!("hub_page.js");
const WINDOW: &str = "main";
/// Whether the board holds unsent words, and whether it holds some in the page alone. A hub's page
/// is a stranger: of the answer only `true` and `false` are read, and anything else is "maybe".
#[cfg(any(target_os = "android", target_os = "ios"))]
const UNSENT: &str = include_str!("../../../web/unsent.js");
#[cfg(any(target_os = "android", target_os = "ios"))]
const IN_MEMORY: &str = include_str!("../../../web/unsent-memory.js");
/// Whether the page is a board at all. One still on its way leaves the app's own page up, whose
/// filled fields the two scripts above would take for a board's words.
#[cfg(any(target_os = "android", target_os = "ios"))]
const ON_BOARD: &str = "location.hostname === '127.0.0.1'";
/// How long a page is given to answer.
#[cfg(any(target_os = "android", target_os = "ios"))]
const SAYS: Duration = Duration::from_secs(1);
#[cfg(any(target_os = "android", target_os = "ios"))]
const LOSES: &str = "Unsent words on this page will be lost.";
#[cfg(any(target_os = "android", target_os = "ios"))]
const MAY_LOSE: &str = "This page did not answer. Unsent words on it may be lost.";
/// A press on the strip is being looked into: the next one is not heard.
#[cfg(any(target_os = "android", target_os = "ios"))]
static ASKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// How long a row of the list waits for its hub, each time it is asked: one that refuses is asked
/// again before it is believed.
const ANSWERS: Duration = Duration::from_secs(3);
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
    /// The hub whose board was last shown, for the list to mark.
    shown: Mutex<Option<String>>,
    /// Whether the kept board was left with unsent words; `None`: it did not say.
    unsent: Mutex<Option<bool>>,
    /// The app's page as the web view first had it.
    home: Mutex<Option<Url>>,
}

struct Open {
    id: String,
    /// As the strip shows it; kept here so that the way back reads no key store.
    name: Option<String>,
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
    /// Its board is kept behind the list: the way back to it loads nothing anew.
    open: bool,
    /// Its board was the last one opened: the one to open at a start.
    last: bool,
}

impl From<agent_fleet_phone::Hub> for HubView {
    fn from(hub: agent_fleet_phone::Hub) -> Self {
        Self {
            id: hub.id,
            address: hub.address,
            name: hub.name,
            open: false,
            last: false,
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
    let hubs = hubs_of(&app)?;
    let list = hubs.list()?;
    let last = hubs.last()?;
    let shown = lock(&app.way)
        .kept()
        .then(|| lock(&app.shown).clone())
        .flatten();
    let marked = list.into_iter().map(HubView::from).map(|mut hub| {
        hub.open = shown.as_ref() == Some(&hub.id);
        hub.last = last.as_ref() == Some(&hub.id);
        hub
    });
    Ok(marked.collect())
}

/// What a link would pair with, for the person to see first. Nothing is sent.
#[tauri::command]
fn read_link(link: String) -> Result<HubView, Trouble> {
    let link = read(&link)?;
    Ok(HubView {
        id: String::new(),
        address: link.address().to_owned(),
        name: link.name().map(str::to_owned),
        open: false,
        last: false,
    })
}

#[tauri::command]
async fn pair(app: State<'_, App>, link: String, device: String) -> Result<HubView, Trouble> {
    let link = read(&link)?;
    let hubs = hubs_of(&app)?;
    // "Cancel" leaves the pairing to run on: the hub is then in the list, and no board opens.
    let paired = unless_left(&app.way, hubs.pair(&link, &device))
        .await
        .ok_or_else(|| Trouble::new("stale", "the person left"))?;
    paired.map(HubView::from).map_err(|e| match e {
        PairError::Hub(why) => why.into(),
        PairError::Vault(why) => why.into(),
        other => Trouble::new("other", other),
    })
}

/// Whether the hub `id` answers, for its row in the list: `ok`, `refused`, or `away` when it has
/// not answered in three seconds. One refusal alone is not believed. The app's own connection: no
/// web view, cookie or forwarder.
#[tauri::command]
async fn check(app: State<'_, App>, id: String) -> Result<&'static str, Trouble> {
    let hubs = hubs_of(&app)?;
    let answer = match hubs.probe_within(&id, ANSWERS).await {
        Ok(Some(Ok(()))) => "ok",
        Ok(Some(Err(Failure::Refused))) => "refused",
        _ => "away",
    };
    // Nothing of a refused hub's kept board can be sent: it is not kept, nor asked about.
    if answer == "refused" {
        let open = app.open.lock().await;
        if open.as_ref().is_some_and(|open| open.id == id) {
            lock(&app.way).release();
        }
    }
    Ok(answer)
}

/// Goes back to the kept board of the hub `id`, over the same forwarder: nothing is cleared and
/// no new secret made, so what its page kept is there: `went`. `no`: there is no such way (the
/// system took the forwarder's port), and the board is opened as usual.
///
/// The hub is not waited for. Its answer is listened for, and acts only while this way back's
/// board is still up.
#[tauri::command]
async fn back<R: Runtime>(
    window: WebviewWindow<R>,
    app: State<'_, App>,
    id: String,
) -> Result<&'static str, Trouble> {
    let turn = lock(&app.way).ask("the way back");
    let open = app.open.lock().await;
    let Some(open) = open.as_ref().filter(|open| open.id == id) else {
        return Ok("no");
    };
    if !open.forwarder.alive().await {
        return Ok("no");
    }
    let hubs = hubs_of(&app)?;
    let Some(at) = lock(&app.way).back(turn) else {
        return Ok("no");
    };
    let gone = Url::parse(&at).ok().map(|at| window.navigate(at));
    if !matches!(gone, Some(Ok(()))) {
        let mut way = lock(&app.way);
        way.leave(None, "a way back that did not load");
        return Err(Trouble::new("other", "the board did not open"));
    }
    show_hub(&window, open.name.as_deref());
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn(async move {
        let looked = hubs.probe(&id).await;
        if let Ok(Some(seen)) = &looked {
            told(&format!(
                "late: visit {turn}, the hub was looked at: {seen:?}"
            ));
        }
        match looked {
            Ok(Some(Err(agent_fleet_phone::Failure::Refused))) => {
                refused_late(&app, turn, &id, "a late refusal")
            }
            // Any other failure is "away", as on the hub's row: a hub on its way down takes the
            // connection and drops it, which reads as another hub's.
            Ok(Some(Err(_))) => away_late(&app, turn, &id, at).await,
            _ => {}
        }
    });
    Ok("went")
}

/// The hub refuses the phone: off its board, whose every request is refused, to the app's page,
/// which says it and tries again. Nothing of that board can be sent any more, so it is not kept.
fn refused_late<R: Runtime>(app: &AppHandle<R>, turn: Turn, id: &str, by: &'static str) {
    if go_home_if(app, &format!("open={id}"), Some((turn, None)), by) {
        lock(&app.state::<App>().way).release();
        told(&format!("{by}: went to the app's page"));
    }
}

/// Leaves the board of the hub `id` when the hub refuses one of its requests: its page would ask
/// for a token, and the hub reads none from a phone. Only the visit in which the request began is
/// left; the page itself has no part in it.
fn watch_refusals<R: Runtime>(app: &AppHandle<R>, id: &str) -> Watch {
    let (app, id) = (app.clone(), id.to_owned());
    Box::new(move || {
        let up = lock(&app.state::<App>().way).up();
        let (app, id) = (app.clone(), id.clone());
        Box::new(move || {
            let Some(turn) = up else { return };
            // Not on the forwarder's own task, which ends with the forwarder.
            tauri::async_runtime::spawn(async move {
                refused_late(&app, turn, &id, "a refused request");
            });
        })
    })
}

/// The hub does not answer: off its board to the waiting screen, the board kept at `at`. Not over
/// words that the page alone holds.
async fn away_late<R: Runtime>(app: &AppHandle<R>, turn: Turn, id: &str, at: String) {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    if let Some(window) = app.get_webview_window(WINDOW) {
        let until = tokio::time::Instant::now() + SAYS;
        let there = asks(&window, ON_BOARD);
        let (all, memory) = (asks(&window, UNSENT), asks(&window, IN_MEMORY));
        // A hub may be found away before its board's page is there: nothing to ask then.
        let there = answered(there, until).await;
        told(&format!("late away: is the page a board: {there:?}"));
        if there != Some(false) {
            let all = answered(all, until).await;
            let memory = answered(memory, until).await;
            told(&format!(
                "late away: unsent {all:?}, in the page alone {memory:?}"
            ));
            if memory == Some(true) {
                return told("late away: stays, the page alone holds words");
            }
            let state = app.state::<App>();
            if !lock(&state.way).still_up(turn) {
                return told(&format!("late away: visit {turn} of the board is over"));
            }
            *lock(&state.unsent) = all;
        }
    }
    if go_home_if(
        app,
        &format!("wait={id}"),
        Some((turn, Some(at))),
        "a hub found away",
    ) {
        told("late away: went to the waiting screen");
    }
}

/// A page came where the board should be. The forwarder's bare word that the hub is away is no
/// board: to the waiting screen, whichever load brought it and whatever became of the look at the
/// hub. The page is only asked; it can send the app nowhere.
#[cfg(any(target_os = "android", target_os = "ios"))]
async fn away_if_bare<R: Runtime>(app: AppHandle<R>, at: String) {
    let state = app.state::<App>();
    let up = lock(&state.way).up();
    let Some(turn) = up else {
        return told("page: not looked at, no visit of the board is up");
    };
    let shown = lock(&state.shown).clone();
    let Some(id) = shown else {
        return told(&format!(
            "page: visit {turn}, not looked at, no hub is shown"
        ));
    };
    let Some(window) = app.get_webview_window(WINDOW) else {
        return told(&format!("page: visit {turn}, not looked at, no window"));
    };
    // The two that count as away, as for the way back.
    let words = [Failure::Unreachable, Failure::NotThisHub].map(|why| why.to_string());
    let bare = format!(
        "document.contentType === 'text/plain' && {words:?}.includes(document.body.textContent)"
    );
    let until = tokio::time::Instant::now() + SAYS;
    let bare = answered(asks(&window, &bare), until).await;
    told(&format!("page: visit {turn}, is it bare text: {bare:?}"));
    if bare != Some(true) {
        return;
    }
    if !lock(&state.way).still_up(turn) {
        return told(&format!("page: visit {turn} of the board is over"));
    }
    // It holds no words, and cannot say what the board has in storage.
    *lock(&state.unsent) = None;
    let late = Some((turn, Some(at)));
    if go_home_if(&app, &format!("wait={id}"), late, "a page that is no board") {
        told("page: went to the waiting screen");
    }
}

/// Before another hub takes the kept board's place: `no`, `yes`, or `maybe`.
#[tauri::command]
fn unsent(app: State<'_, App>) -> &'static str {
    if !lock(&app.way).kept() {
        return "no";
    }
    match *lock(&app.unsent) {
        Some(false) => "no",
        Some(true) => "yes",
        None => "maybe",
    }
}

/// The person went elsewhere: a board still being opened does not appear.
#[tauri::command]
fn cancel(app: State<'_, App>) {
    lock(&app.way).cancel("the app's page, which went elsewhere");
}

/// Drops the forwarder of the hub `id` (of any, for `None`), which holds that hub's key, and
/// what the web view kept. Asked by the app's page, so no board is loaded.
async fn disconnect<R: Runtime>(
    window: &WebviewWindow<R>,
    app: &App,
    id: Option<&str>,
) -> Result<(), Trouble> {
    lock(&app.way).cancel("a hub forgotten, or a start over");
    let mut open = app.open.lock().await;
    if id.is_none_or(|id| open.as_ref().is_some_and(|o| o.id == id)) {
        lock(&app.way).release();
        *open = None;
    }
    // Another hub's board is kept: the web view holds only what is its own.
    if open.is_some() {
        return Ok(());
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
        let watch = watch_refusals(window.app_handle(), &id);
        let forwarder = match hubs.forward(&id, Some(watch)).await {
            Ok(Some(forwarder)) => forwarder,
            Ok(None) => return Err(none()),
            Err(ForwardError::Vault(e)) => return Err(e.into()),
            Err(e) => return Err(Trouble::new("other", e)),
        };
        let origin = forwarder.origin();
        let id = id.clone();
        let name = name.clone();
        Ok((
            Open {
                id,
                name,
                forwarder,
            },
            origin,
        ))
    };
    let shown = &app.shown;
    let go = |open: &Open| {
        let failed = || Trouble::new("other", "the board did not open");
        let launch = Url::parse(&open.forwarder.launch_url()).map_err(|_| failed())?;
        window.navigate(launch).map_err(|_| failed())?;
        *lock(shown) = Some(open.id.clone());
        show_hub(&window, open.name.as_deref());
        Ok(())
    };
    let stale = Trouble::new("stale", "another call took over");
    switch(&app.way, &app.open, probe, make, go, stale).await?;
    // The board is up: a store that will not take this only costs the next start the list.
    let _ = hubs.opened(&id);
    Ok(())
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
    /// The UIButton and its height constraint, both held by the view hierarchy.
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

    let name = name.and_then(|name| {
        let shown = std::ffi::CString::new(format!("{name} ▾")).ok()?;
        let heard = std::ffi::CString::new(format!("{name}, switch hub")).ok()?;
        Some((shown, heard))
    });
    // For the main thread, where `with_webview` runs.
    let _ = window.with_webview(move |_| {
        if let (Some((shown, heard)), Some(strip)) = (&name, STRIP.get()) {
            // SAFETY: the button is live, and this is the main thread.
            unsafe {
                let text: *mut AnyObject =
                    msg_send![class!(NSString), stringWithUTF8String: shown.as_ptr()];
                // UIControlStateNormal.
                let _: () = msg_send![strip.label, setTitle: text, forState: 0usize];
                let text: *mut AnyObject =
                    msg_send![class!(NSString), stringWithUTF8String: heard.as_ptr()];
                let _: () = msg_send![strip.label, setAccessibilityLabel: text];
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
    use block2::RcBlock;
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
        // is one of UIView, UIButton, UIAction, UIFont, UILayoutGuide, NSLayoutAnchor or NSLayoutConstraint.
        unsafe {
            let view = webview.inner().cast::<AnyObject>();
            let parent: *mut AnyObject = msg_send![view, superview];
            if parent.is_null() {
                return;
            }
            let color: *mut AnyObject = msg_send![class!(UIColor), systemBackgroundColor];
            let _: () = msg_send![parent, setBackgroundColor: color];
            // UIButtonTypeCustom.
            let label: Retained<AnyObject> = msg_send![class!(UIButton), buttonWithType: 0isize];
            let title: *mut AnyObject = msg_send![&*label, titleLabel];
            let font: *mut AnyObject =
                msg_send![class!(UIFont), monospacedSystemFontOfSize: 13.0f64, weight: 0.4f64];
            let _: () = msg_send![title, setFont: font];
            // NSLineBreakByTruncatingTail.
            let _: () = msg_send![title, setLineBreakMode: 4isize];
            // The system's colours follow light and dark by themselves.
            let ink: *mut AnyObject = msg_send![class!(UIColor), labelColor];
            let _: () = msg_send![&*label, setTitleColor: ink, forState: 0usize];
            // The strip and the status bar's place above it have one ground: the parent's.
            let paper: *mut AnyObject = msg_send![class!(UIColor), systemBackgroundColor];
            let _: () = msg_send![&*label, setBackgroundColor: paper];
            let pressed = RcBlock::new(|_: *mut AnyObject| strip_pressed());
            let action: *mut AnyObject = msg_send![class!(UIAction), actionWithHandler: &*pressed];
            // UIControlEventTouchUpInside.
            let _: () = msg_send![&*label, addAction: action, forControlEvents: 1usize << 6];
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

/// The app, for the press on the strip: the system calls in with nothing of ours.
#[cfg(any(target_os = "android", target_os = "ios"))]
static PRESSED: std::sync::OnceLock<AppHandle> = std::sync::OnceLock::new();

/// The press on the strip: to the list of hubs, with the board kept. Words the board would not
/// have again after it is loaded anew are asked about first, on the board.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn strip_pressed() {
    use std::sync::atomic::Ordering;

    /// Lets the next press be heard, however this one ends.
    struct Asking;
    impl Drop for Asking {
        fn drop(&mut self) {
            ASKING.store(false, Ordering::SeqCst);
        }
    }

    told("strip: pressed");
    let Some(app) = PRESSED.get() else {
        return told("strip: no app yet");
    };
    if ASKING.swap(true, Ordering::SeqCst) {
        return told("strip: an earlier press is still being looked into");
    }
    let asking = Asking;
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _asking = asking;
        if let Some(window) = app.get_webview_window(WINDOW) {
            // Both asked at once: a page that hangs holds the press for `SAYS`, not twice that.
            let until = tokio::time::Instant::now() + SAYS;
            let there = asks(&window, ON_BOARD);
            let (all, memory) = (asks(&window, UNSENT), asks(&window, IN_MEMORY));
            // Nothing was typed into a board that is not there yet, and what it keeps is as the
            // last look found it.
            if answered(there, until).await == Some(false) {
                told("strip: the board is not there yet, to the list");
                go_home(&app, "hubs", "a press on the strip");
                return;
            }
            *lock(&app.state::<App>().unsent) = answered(all, until).await;
            match answered(memory, until).await {
                Some(false) => {
                    told("strip: to the list");
                    go_home(&app, "hubs", "a press on the strip");
                    told("strip: went");
                }
                Some(true) => {
                    told("strip: asking, words will be lost");
                    ask_before_leaving(&window, LOSES);
                }
                None => {
                    told("strip: asking, the page did not say");
                    ask_before_leaving(&window, MAY_LOSE);
                }
            }
        } else {
            told("strip: no window");
        }
    });
}

/// For the device tests, in a debug build: a line in the system's log.
fn told(line: &str) {
    if !cfg!(debug_assertions) {
        return;
    }
    // Android's log takes what is written to stderr.
    #[cfg(not(target_os = "ios"))]
    eprintln!("{line}");
    // iOS's does not.
    #[cfg(target_os = "ios")]
    {
        unsafe extern "C" {
            fn syslog(priority: std::ffi::c_int, format: *const std::ffi::c_char, ...);
        }
        if let Ok(line) = std::ffi::CString::new(line) {
            // SAFETY: the format takes one string, and `line` is one.
            unsafe { syslog(3, c"%s".as_ptr(), line.as_ptr()) };
        }
    }
}

/// Puts `script` to the page; its answer comes later.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn asks<R: Runtime>(
    window: &WebviewWindow<R>,
    script: &str,
) -> tokio::sync::oneshot::Receiver<String> {
    let (say, said) = tokio::sync::oneshot::channel();
    let say = Mutex::new(Some(say));
    // A script that could not be put leaves no sender: no answer.
    let _ = window.eval_with_callback(script, move |answer| {
        if let Some(say) = lock(&say).take() {
            let _ = say.send(answer);
        }
    });
    said
}

/// What the page said, if it said `true` or `false` in time.
#[cfg(any(target_os = "android", target_os = "ios"))]
async fn answered(
    said: tokio::sync::oneshot::Receiver<String>,
    until: tokio::time::Instant,
) -> Option<bool> {
    let answer = tokio::time::timeout_at(until, said).await.ok()?.ok()?;
    match answer.as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// The system's own question over the board, which no page answers: "Stay", or "Go".
#[cfg(target_os = "android")]
fn ask_before_leaving<R: Runtime>(window: &WebviewWindow<R>, words: &'static str) {
    let _ = window.with_webview(move |webview| {
        webview.jni_handle().exec(move |env, activity, _| {
            let asked = (|| -> jni::errors::Result<()> {
                let words = jni::objects::JObject::from(env.new_string(words)?);
                env.call_method(
                    activity,
                    "askBeforeLeaving",
                    "(Ljava/lang/String;)V",
                    &[(&words).into()],
                )?;
                Ok(())
            })();
            if asked.is_err() {
                let _ = env.exception_clear();
            }
        });
    });
}

#[cfg(target_os = "ios")]
fn ask_before_leaving<R: Runtime>(window: &WebviewWindow<R>, words: &'static str) {
    use block2::{Block, RcBlock};
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};

    let words = std::ffi::CString::new(words).expect("no nul in the words");
    let _ = window.with_webview(move |webview| {
        // SAFETY: `inner` is the live WKWebView, and this runs on the main thread; every message
        // is one of UIView, UIWindow, UIViewController, UIAlertController or UIAlertAction.
        unsafe {
            let text = |c: &std::ffi::CStr| -> *mut AnyObject {
                msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()]
            };
            // UIAlertControllerStyleAlert.
            let alert: *mut AnyObject = msg_send![
                class!(UIAlertController),
                alertControllerWithTitle: std::ptr::null_mut::<AnyObject>(),
                message: text(&words),
                preferredStyle: 1isize
            ];
            // UIAlertActionStyleCancel.
            let stay: *mut AnyObject = msg_send![
                class!(UIAlertAction),
                actionWithTitle: text(c"Stay"),
                style: 1isize,
                handler: std::ptr::null::<Block<dyn Fn(*mut AnyObject)>>()
            ];
            let leave = RcBlock::new(|_: *mut AnyObject| leave_board());
            let go: *mut AnyObject = msg_send![
                class!(UIAlertAction),
                actionWithTitle: text(c"Go"),
                style: 0isize,
                handler: &*leave
            ];
            let _: () = msg_send![alert, addAction: stay];
            let _: () = msg_send![alert, addAction: go];
            let view = webview.inner().cast::<AnyObject>();
            let shown: *mut AnyObject = msg_send![view, window];
            let root: *mut AnyObject = msg_send![shown, rootViewController];
            // One question at a time.
            let over: *mut AnyObject = msg_send![root, presentedViewController];
            if !over.is_null() {
                told("strip: not asked, something is presented already");
                return;
            }
            let _: () = msg_send![
                root,
                presentViewController: alert,
                animated: true,
                completion: std::ptr::null::<Block<dyn Fn()>>()
            ];
        }
    });
}

/// "Go", on the system's question.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn leave_board() {
    if let Some(app) = PRESSED.get() {
        let app = app.clone();
        tauri::async_runtime::spawn(async move { go_home(&app, "hubs", "a press on the strip") });
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kirmalyshev_agentfleet_phone_MainActivity_leaveBoard(
    _env: *mut std::ffi::c_void,
    _activity: *mut std::ffi::c_void,
) {
    leave_board();
}

/// `MainActivity.stripPressed`, which the strip's click listener calls.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kirmalyshev_agentfleet_phone_MainActivity_stripPressed(
    _env: *mut std::ffi::c_void,
    _activity: *mut std::ffi::c_void,
) {
    strip_pressed();
}

/// Leaves the board for the app's page. `then` is the part after `#`.
fn go_home<R: Runtime>(app: &AppHandle<R>, then: &str, by: &'static str) {
    go_home_if(app, then, None, by);
}

/// [`go_home`], for a late answer of the way back `late.0` only while its board is up; `false`:
/// nothing was done, and the log says why. `late.1` is where that way back went.
fn go_home_if<R: Runtime>(
    app: &AppHandle<R>,
    then: &str,
    late: Option<(Turn, Option<String>)>,
    by: &'static str,
) -> bool {
    let Some(window) = app.get_webview_window(WINDOW) else {
        told(&format!("home: not gone, no window; asked by {by}"));
        return false;
    };
    let state = app.state::<App>();
    // Where the board is, for the way back; asked before the lock, which the answer may need.
    let mut at = window.url().ok().map(String::from);
    {
        let mut way = lock(&state.way);
        if let Some((turn, went)) = late {
            if !way.still_up(turn) {
                told(&format!(
                    "home: not gone, visit {turn} of the board is over; asked by {by}"
                ));
                return false;
            }
            // A board that never loaded may leave another page's address here.
            if let Some(went) = went {
                let origin = Url::parse(&went).ok().map(|url| url.origin());
                at = at
                    .filter(|at| Url::parse(at).ok().map(|url| url.origin()) == origin)
                    .or(Some(went));
            }
        }
        way.leave(at, by);
    }
    show_hub(&window, None);
    let home = lock(&state.home).clone();
    if let Some(home) = home {
        static TRIPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let trip = TRIPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _ = window.navigate(nav::home_for(&home, trip, then));
    }
    true
}

/// Back in the foreground. The system may have taken a suspended app's port away: then the
/// board is opened again, through the app's page.
async fn resumed<R: Runtime>(app: AppHandle<R>) {
    let state = app.state::<App>();
    let open = state.open.lock().await;
    let Some(open) = &*open else { return };
    let on_board = lock(&state.way).board().is_some();
    if on_board && !open.forwarder.alive().await {
        *lock(&state.unsent) = None;
        go_home(&app, &format!("open={}", open.id), "a lost port");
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
            check,
            back,
            unsent,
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
                                lock(&state.way).leave(None, "a load of the app's page");
                                *lock(&state.unsent) = None;
                            }
                            show_hub(&window, None);
                        }
                        #[cfg(any(target_os = "android", target_os = "ios"))]
                        if load.event() == PageLoadEvent::Finished && !nav::is_app_page(load.url())
                        {
                            let app = window.app_handle().clone();
                            let at = load.url().to_string();
                            tauri::async_runtime::spawn(away_if_bare(app, at));
                        }
                    })
                    .build()?;
            #[cfg(any(target_os = "android", target_os = "ios"))]
            let _ = PRESSED.set(app.handle().clone());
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
