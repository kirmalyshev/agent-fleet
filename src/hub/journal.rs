//! `GET /journal` (#2656): the journal's lines, read off the log. Every token that opens the
//! hub's other routes reads it: a peer's opens only its link, a phone only its own paths.

use axum::Json;
use axum::extract::{Query, State as AxState};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;

use super::{Reject, Shared, reject};
use crate::store::JournalSought;

/// The most lines one read answers with.
const MOST: usize = 200;

#[derive(Deserialize)]
pub(super) struct Which {
    /// The day in UTC.
    day: Option<chrono::NaiveDate>,
    author: Option<String>,
    task: Option<String>,
    goal: Option<String>,
    n: Option<usize>,
}

/// `{lines, more}`: the newest first, and whether older ones were left out.
pub(super) async fn get_journal(
    AxState(hub): AxState<Shared>,
    Query(which): Query<Which>,
) -> Response {
    let sought = JournalSought {
        day: which.day,
        author: which.author.as_deref(),
        task: which.task.as_deref(),
        goal: which.goal.as_deref(),
    };
    let most = which.n.unwrap_or(MOST).min(MOST);
    // One past what is asked says whether there are more.
    let read = hub.lock().unwrap().store.journal(&sought, most + 1);
    match read {
        Ok(mut lines) => {
            let more = lines.len() > most;
            lines.truncate(most);
            Json(json!({ "lines": lines, "more": more })).into_response()
        }
        Err(e) => reject(Reject::Internal(e.to_string())),
    }
}
