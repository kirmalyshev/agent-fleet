//! What was said in panes (#2509): a `said.kept` is stored without its text, which lies in a
//! table of its own, is read by `GET /said` and deleted by `POST /said/forget`. Nothing here
//! prints a text or puts one in a refusal.

use axum::extract::{Query, State as AxState};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Accepted, Hub, Reject, Scope, Shared, commit, operator_only, reject};
use crate::event::{self, Known, Speaker};
use crate::mask::mask;
use crate::store;

/// The most of one record that is kept, in bytes: what a person typed, and an agent's answer.
const PROMPT_KEPT: usize = 8 * 1024;
const REPLY_KEPT: usize = 4 * 1024;

/// The most records one read answers with.
const MOST: usize = 500;

/// Cuts and masks the text of a posted `said.kept`, before the hub's lock is taken: the work
/// grows with the text, and nobody waits on the lock for it.
pub(super) fn prepare(raw: &mut Value) {
    if raw["type"] != "said.kept" {
        return;
    }
    let speaker = serde_json::from_value(raw["data"]["speaker"].clone());
    if let (Ok(speaker), Some(text)) = (speaker, raw["data"]["text"].as_str()) {
        let text = kept(text, speaker);
        raw["data"]["text"] = text.into();
    }
}

/// What of `text` is kept: cut to twice the limit, masked, then cut to the limit. A secret the
/// first cut split stands past what the second keeps.
fn kept(text: &str, speaker: Speaker) -> String {
    let most = limit(speaker);
    let first = &text[..text.floor_char_boundary(2 * most)];
    cut(mask(first), most)
}

fn limit(speaker: Speaker) -> usize {
    match speaker {
        Speaker::Person => PROMPT_KEPT,
        Speaker::Agent => REPLY_KEPT,
    }
}

impl Hub {
    /// Stores a `said.kept`: the text masked and cut, as [`prepare`] did for a posted one, and
    /// kept apart from the event.
    pub(super) fn keep_said(&mut self, mut e: event::Envelope<Known>) -> Result<Accepted, Reject> {
        let Known::SaidKept(said) = &mut e.body else {
            return Err(Reject::Internal("not a said.kept".into()));
        };
        let Some(text) = said.text.take() else {
            return Err(Reject::BadRequest("a said.kept carries its text".into()));
        };
        let text = kept(&text, said.speaker);
        said.chars = u32::try_from(text.chars().count()).unwrap_or(u32::MAX);
        let e = e.into_event();
        if self
            .store
            .append_said(&e, &text)
            .map_err(|err| Reject::Internal(err.to_string()))?
        {
            self.events += 1;
        }
        self.applied(e)
    }
}

/// `text`, cut at the last whole character `most` leaves room for.
fn cut(mut text: String, most: usize) -> String {
    if text.len() > most {
        text.truncate(text.floor_char_boundary(most));
        text.push('…');
    }
    text
}

#[derive(Deserialize)]
pub(super) struct Which {
    id: Option<String>,
    agent: Option<String>,
    day: Option<String>,
}

impl From<Which> for store::Said {
    fn from(w: Which) -> Self {
        store::Said {
            id: w.id,
            agent: w.agent,
            day: w.day,
        }
    }
}

/// Whether a token of `scope` may read the texts `which` picks. The operator's token reads all.
/// A host's token reads one agent of that host: the hub cannot tell its agents apart.
fn may_read(scope: &Scope, agent: Option<&str>) -> Result<(), Reject> {
    let Some(host) = scope.host() else {
        return Ok(());
    };
    let own = agent
        .and_then(|a| a.strip_prefix("agent:"))
        .and_then(|a| a.split_once('/'))
        .is_some_and(|(of, _)| of == host);
    match own {
        true => Ok(()),
        false => Err(Reject::Forbidden(
            "a host's token reads what was said by one agent of that host: name it".into(),
        )),
    }
}

pub(super) async fn get_said(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Query(which): Query<Which>,
) -> Response {
    let read = may_read(&scope, which.agent.as_deref()).and_then(|()| {
        hub.lock()
            .unwrap()
            .store
            .said(&which.into(), MOST)
            .map_err(|e| Reject::Internal(e.to_string()))
    });
    match read {
        Ok(found) => {
            let found: Vec<Value> = found
                .into_iter()
                .map(|(event, text)| json!({ "event": event, "text": text }))
                .collect();
            Json(found).into_response()
        }
        Err(r) => reject(r),
    }
}

/// How often a busy write-ahead file is tried again, and how long apart.
const CLEARS: usize = 5;
const APART: std::time::Duration = std::time::Duration::from_millis(200);

/// Runs `work` on the connection that writes: the committer's, off the async threads, as it
/// may wait out a commit; the hub's own where no committer runs.
async fn on_writer<T: Send + 'static>(
    hub: &Shared,
    work: impl FnOnce(Writer<'_>) -> anyhow::Result<T> + Send + 'static,
) -> Result<T, Reject> {
    let hub = hub.clone();
    let done = tokio::task::spawn_blocking(move || {
        let committer = hub.lock().unwrap().committer.clone();
        match committer {
            Some(c) => work(Writer::Committer(&c)),
            None => work(Writer::Hub(&hub.lock().unwrap().store)),
        }
    });
    done.await
        .map_err(|e| Reject::Internal(e.to_string()))?
        .map_err(|e| Reject::Internal(e.to_string()))
}

enum Writer<'a> {
    Committer(&'a commit::Committer),
    Hub(&'a store::Store),
}

impl Writer<'_> {
    fn forget_said(&self, which: &store::Said) -> anyhow::Result<usize> {
        match self {
            Writer::Committer(c) => c.forget_said(which),
            Writer::Hub(s) => Ok(s.forget_said(which)?.len()),
        }
    }

    fn clear_wal(&self) -> anyhow::Result<bool> {
        match self {
            Writer::Committer(c) => c.clear_wal(),
            Writer::Hub(s) => s.clear_wal(),
        }
    }
}

/// Empties the write-ahead file of the pages from before a delete; `false` when a reader stood
/// in the way every time. The hub's lock is free between the tries.
async fn clear_wal(hub: &Shared) -> Result<bool, Reject> {
    for again in 0..CLEARS {
        if again > 0 {
            tokio::time::sleep(APART).await;
        }
        if on_writer(hub, |w| w.clear_wal()).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) async fn post_forget(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Json(which): Json<Which>,
) -> Response {
    let named = operator_only(&scope).and_then(|()| {
        if which.id.is_none() && which.agent.is_none() && which.day.is_none() {
            return Err(Reject::BadRequest(
                "name what to forget: an id, a day or an agent".into(),
            ));
        }
        Ok(store::Said::from(which))
    });
    let gone = match named {
        Ok(which) => on_writer(&hub, move |w| w.forget_said(&which)).await,
        Err(r) => Err(r),
    };
    let done = match gone {
        Ok(forgotten) => clear_wal(&hub).await.map(|cleared| (forgotten, cleared)),
        Err(r) => Err(r),
    };
    match done {
        Ok((forgotten, cleared)) => {
            Json(json!({ "forgotten": forgotten, "cleared": cleared })).into_response()
        }
        Err(r) => reject(r),
    }
}

#[cfg(test)]
mod tests;
