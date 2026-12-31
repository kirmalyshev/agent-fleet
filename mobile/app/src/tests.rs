//! What a page from a hub may ask of the app: nothing. Tauri's own check, on its mock runtime.

use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::test::{INVOKE_KEY, get_ipc_response, mock_builder};
use tauri::webview::InvokeRequest;
use tauri::{WebviewUrl, WebviewWindowBuilder};

use super::*;

fn ask(from: &str, command: &str) -> Result<(), String> {
    let app = mock_builder()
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
        .build(tauri::generate_context!())
        .unwrap();
    let window = WebviewWindowBuilder::new(&app, WINDOW, WebviewUrl::default())
        .build()
        .unwrap();
    let request = InvokeRequest {
        cmd: command.into(),
        callback: CallbackFn(0),
        error: CallbackFn(1),
        url: from.parse().unwrap(),
        body: InvokeBody::Json(serde_json::json!({ "link": "x", "id": "x", "device": "x" })),
        headers: Default::default(),
        invoke_key: INVOKE_KEY.to_string(),
    };
    get_ipc_response(&window, request)
        .map(drop)
        .map_err(|e| e.to_string())
}

#[test]
fn a_hub_page_is_refused_every_command() {
    for command in [
        "hubs",
        "read_link",
        "pair",
        "forget",
        "start_over",
        "open",
        "check",
        "back",
        "unsent",
        "cancel",
        "launch_cookies",
        "plugin:barcode-scanner|scan",
        "plugin:event|listen",
        "plugin:webview|create_webview_window",
    ] {
        for from in ["http://127.0.0.1:5000/", "https://example.com/"] {
            let said = ask(from, command).expect_err(command);
            assert!(
                said.contains("not allowed") || said.contains("not found"),
                "{command} from {from}: {said}"
            );
        }
    }
    // The app's own page is answered: the refusal above is for where it came from.
    let own = if cfg!(windows) {
        "http://tauri.localhost/"
    } else {
        "tauri://localhost/"
    };
    let said = ask(own, "read_link").expect_err("x is no link");
    assert!(said.contains("pairing link"), "{said}");
}

/// A refusal ends the visit in which its request began, and no later one; that board is not kept.
#[tokio::test]
async fn a_refused_request_leaves_only_the_visit_it_began_in() {
    let app = mock_builder()
        .manage(App::default())
        .build(tauri::generate_context!())
        .unwrap();
    let _window = WebviewWindowBuilder::new(&app, WINDOW, WebviewUrl::default())
        .build()
        .unwrap();
    let state = app.state::<App>();
    let boards = tokio::sync::Mutex::new(None);
    let shows = async || {
        let made = async { Ok(((), "http://127.0.0.1:1".to_owned())) };
        let shown = switch(
            &state.way,
            &boards,
            async { Ok(()) },
            made,
            |_| Ok(()),
            "stale",
        );
        shown.await.unwrap();
    };
    let watch = watch_refusals(app.handle(), "a");

    shows().await;
    let earlier = watch();
    lock(&state.way).leave(None, "a test");
    // Begun with no board up.
    let between = watch();
    shows().await;
    let now = watch();
    earlier();
    between();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(lock(&state.way).board().is_some());

    now();
    for _ in 0..100 {
        if lock(&state.way).board().is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The board is left first, and let go of right after.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let way = lock(&state.way);
    assert!(way.board().is_none() && !way.kept());
}
