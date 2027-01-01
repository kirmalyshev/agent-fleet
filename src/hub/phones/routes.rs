//! What a paired phone reaches, and what the operator asks about phones on the board's port
//! (docs/PROTOCOL.md, "Phones").

use std::sync::Arc;

use axum::extract::{ConnectInfo, DefaultBodyLimit, Extension, Request, State as AxState};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use qrcode::{Color, EcLevel, QrCode};
use serde::Deserialize;
use serde_json::json;

use super::Peer;
use super::store::{Moment, Offered, Phones};
use crate::hub::{
    MAX_IMAGE_BYTES, Scope, Shared, app::app_file, board_page, chats, differs, error, files, fonts,
    get_board, get_did, get_disk, get_field, get_flow, get_image, get_kept, get_names,
    get_sent_back, get_stats, get_tokens, goals, operator_only, panes, post_answer, post_dismiss,
    post_image, post_task, post_undo, reject, say,
};

/// The routes a paired phone has: the board's, and no other. The hub gives them the operator's
/// right itself, so no token leaves the machine.
pub(in crate::hub) fn phone_router(hub: Shared, operator: Scope) -> Router {
    Router::new()
        .route("/", get(board_page))
        .route("/board/font/{file}", get(fonts::board_font))
        .route("/board/app/{build}/{name}", get(app_file))
        .route("/board", get(get_board))
        .route("/board/differs", differs::route())
        .route("/board/answer", post(post_answer))
        .route("/board/undo", post(post_undo))
        .route("/board/task", post(post_task))
        .route("/board/dismiss", post(post_dismiss))
        .route("/board/say", get(say::get_say).post(say::post_say))
        .route("/board/retake", post(chats::post_retake))
        .route("/board/goals", post(goals::press::post_goal))
        .route("/board/goals/goal", get(goals::get_goal))
        .route("/board/goals/history", get(goals::get_history))
        .route("/board/goals/none", get(goals::get_no_goal))
        .route("/board/goals/reached", get(goals::get_reached))
        .route(
            "/board/goals/proposals",
            get(goals::proposals::get_proposals),
        )
        .route(
            "/board/goals/rules",
            get(goals::rules::get_rules).post(goals::rules::post_rules),
        )
        .route("/board/goals/rules/models", post(goals::rules::post_models))
        .route(
            "/board/goals/rules/save",
            post(goals::rules::save::post_save),
        )
        .route("/board/goals/notes", get(goals::decisions::get_notes))
        .route(
            "/board/goals/decisions",
            get(goals::decisions::get_decisions),
        )
        .route("/board/panes", get(panes::get_panes))
        .route("/board/pane", get(panes::open_for_phone))
        .route("/stats", get(get_stats))
        .route("/flow", get(get_flow))
        .route("/disk", get(get_disk))
        .route("/did", get(get_did))
        .route("/did/field", get(get_field))
        .route("/did/names", get(get_names))
        .route("/did/sent-back", get(get_sent_back))
        .route("/kept", get(get_kept))
        .route("/tokens", get(get_tokens))
        .route(
            "/asks/{ask}/images",
            post(post_image).layer(DefaultBodyLimit::max(MAX_IMAGE_BYTES)),
        )
        .route("/asks/{ask}/images/{name}", get(get_image))
        .route(
            "/files",
            post(files::post_file).layer(DefaultBodyLimit::max(crate::files::MAX_FILE_BYTES)),
        )
        .route("/files/{file}", get(files::get_file))
        .layer(middleware::from_fn_with_state(
            hub.clone(),
            crate::hub::commit::committed,
        ))
        .layer(middleware::from_fn_with_state(operator, grant))
        .with_state(hub)
}

/// Asked at each request: a removed phone's bytes may still wait in the hub.
async fn grant(
    AxState(operator): AxState<Scope>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    mut req: Request,
    next: Next,
) -> Response {
    if !peer.still_paired() {
        let no = error(StatusCode::UNAUTHORIZED, "this device was removed");
        return crate::hub::unread::refuse(req, no).await;
    }
    req.extensions_mut().insert(operator);
    next.run(req).await
}

/// The listening hub's phones, and the address a pairing code names.
#[derive(Clone)]
pub(in crate::hub) struct Door {
    pub(super) phones: Arc<Phones>,
    pub(super) address: String,
    /// What the app calls this hub.
    pub(super) name: String,
}

#[cfg(test)]
impl Door {
    pub(in crate::hub) fn phones(&self) -> &Phones {
        &self.phones
    }
}

/// The operator's three, to go behind the board port's token check.
pub(in crate::hub) fn operator_routes() -> Router<Shared> {
    Router::new()
        .route("/phones/pair", post(pair))
        .route("/phones/devices", get(devices))
        .route("/phones/remove", post(remove))
}

#[allow(clippy::result_large_err)] // the refusal is the answer
fn door(hub: &Shared, scope: &Scope) -> Result<Door, Response> {
    operator_only(scope).map_err(reject)?;
    let door = hub.lock().unwrap().phones.clone();
    door.ok_or_else(|| {
        error(
            StatusCode::CONFLICT,
            "this hub listens for no phones: set `listen` under [phones] in the fleet.toml of \
             its machine and restart it",
        )
    })
}

/// Disk and the store's lock stay off the async threads.
#[allow(clippy::result_large_err)]
async fn off<T: Send + 'static>(
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> Result<T, Response> {
    let done = tokio::task::spawn_blocking(work).await;
    done.map_err(anyhow::Error::from)
        .and_then(|r| r)
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{e:#}")))
}

async fn pair(AxState(hub): AxState<Shared>, Extension(scope): Extension<Scope>) -> Response {
    let door = match door(&hub, &scope) {
        Ok(door) => door,
        Err(r) => return r,
    };
    let phones = door.phones.clone();
    match off(move || phones.offer(Moment::now())).await {
        Ok(Offered::Code(code)) => {
            let link = door.phones.link(&door.address, &door.name, &code);
            // The page draws these squares (#3175). A link too long for any code has none: the
            // page then says the hub is too old to show one, as for a hub that sends none.
            let qr = squares(&link);
            Json(json!({ "link": link, "minutes": 10, "qr": qr })).into_response()
        }
        Ok(Offered::Paused) => error(
            StatusCode::CONFLICT,
            "pairing is paused after 5 wrong codes: try again in 10 minutes, or restart the hub",
        ),
        Err(r) => r,
    }
}

/// The QR code of `link` without its quiet margin: a row of `0` and `1` per line of squares.
fn squares(link: &str) -> Option<Vec<String>> {
    let code = QrCode::with_error_correction_level(link, EcLevel::L).ok()?;
    let row = |row: &[Color]| {
        row.iter()
            .map(|c| if *c == Color::Dark { '1' } else { '0' })
            .collect()
    };
    Some(code.to_colors().chunks(code.width()).map(row).collect())
}

async fn devices(AxState(hub): AxState<Shared>, Extension(scope): Extension<Scope>) -> Response {
    let door = match door(&hub, &scope) {
        Ok(door) => door,
        Err(r) => return r,
    };
    match off(move || Ok(door.phones.devices())).await {
        Ok(devices) => {
            let devices: Vec<_> = devices
                .iter()
                .map(|d| {
                    json!({ "name": d.name, "paired_at": d.paired_at, "last_seen": d.last_seen })
                })
                .collect();
            Json(json!({ "devices": devices })).into_response()
        }
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct Removal {
    name: String,
}

async fn remove(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Json(b): Json<Removal>,
) -> Response {
    let door = match door(&hub, &scope) {
        Ok(door) => door,
        Err(r) => return r,
    };
    match off(move || door.phones.remove(&b.name)).await {
        Ok(removed) => Json(json!({ "removed": removed })).into_response(),
        Err(r) => r,
    }
}
