//! The board's file uploads (#1713), kept as `files/<ulid>.<ext>` beside the log. Apart from an
//! ask's pictures (`ask-images/<ask>/`): a file is uploaded before any message or ask it is for,
//! and goes by its age, not by an ask's closing. Both count against one total.

use std::path::Path;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Extension, Path as AxPath, Query, State as AxState};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;

use super::{
    Hub, MAX_IMAGES_TOTAL, Reject, Scope, Shared, error, images_total, operator_only, panes, reject,
};
use crate::files;

/// How long a host's word that it can bring files stands; it says it every minute.
const FETCHER_FRESH: Duration = Duration::from_secs(180);

impl Hub {
    /// Whether `text` may go to `to`: its files are here, not too many, and each recipient's
    /// machine can bring them.
    pub(super) fn check_files(&self, text: &str, to: &[&str]) -> Result<(), Reject> {
        let found = files::found(text);
        if found.is_empty() {
            return Ok(());
        }
        if found.len() > files::MAX_FILES_PER_MESSAGE {
            return Err(Reject::BadRequest(format!(
                "a message takes at most {} files",
                files::MAX_FILES_PER_MESSAGE
            )));
        }
        for f in &found {
            if !self.files.as_ref().is_some_and(|d| files::here(d, f.file)) {
                return Err(Reject::BadRequest(format!(
                    "the hub no longer has the file \"{}\"; attach it again",
                    f.name
                )));
            }
        }
        for agent in to {
            let host = crate::agent_id::agent_host(agent).unwrap_or_default();
            let fetches = self
                .fetchers
                .get(host)
                .is_some_and(|at| at.elapsed() < FETCHER_FRESH);
            if !fetches {
                return Err(Reject::Conflict(format!(
                    "{}'s machine ({host}) cannot take files: its host has not said it brings them. Update it, or wait a minute if it or the hub just restarted.",
                    crate::agent_id::short(agent)
                )));
            }
        }
        Ok(())
    }
}

/// The bytes the files and the asks' pictures take together.
fn total(dir: &Path) -> u64 {
    let flat = |d: &Path| -> u64 {
        std::fs::read_dir(d)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|f| f.metadata().ok())
            .map(|m| m.len())
            .sum()
    };
    flat(dir) + images_total(&dir.with_file_name("ask-images"))
}

// ponytail: two uploads at once can both pass the total; one file more than the cap at worst.
fn store(dir: &Path, bytes: &[u8]) -> Result<String, Reject> {
    if bytes.len() > files::MAX_FILE_BYTES {
        return Err(Reject::BadRequest(format!(
            "a file is at most {} MiB",
            files::MAX_FILE_BYTES >> 20
        )));
    }
    let ext = files::kind(bytes).ok_or_else(|| {
        Reject::BadRequest("only pictures (PNG, JPEG, GIF, WebP) and text files".into())
    })?;
    if total(dir) + bytes.len() as u64 > MAX_IMAGES_TOTAL {
        return Err(Reject::Conflict(format!(
            "the hub's files and pictures may take {} MiB in all, and are full; they go after 7 days",
            MAX_IMAGES_TOTAL >> 20
        )));
    }
    if files::short_of_disk(crate::sweep::real_fs, dir, bytes.len()) {
        return Err(Reject::Conflict(
            "the hub's machine is under its disk floor".into(),
        ));
    }
    let name = files::new_name(ext);
    files::write_private(dir, &name, bytes)
        .map_err(|e| Reject::Internal(format!("the file could not be written: {}", e.kind())))?;
    Ok(name)
}

#[derive(Deserialize)]
pub(super) struct Given {
    /// The name the file had where it came from: shown as text only.
    #[serde(default)]
    name: String,
}

/// `POST /files?name=`: the operator's board uploads one file. The answer's `marker` is what a
/// text carries to name it.
pub(super) async fn post_file(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Query(q): Query<Given>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if !panes::same_origin(&headers) {
        return error(StatusCode::FORBIDDEN, "not this hub's own page");
    }
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let dir = hub.lock().unwrap().files.clone();
    let Some(dir) = dir else {
        return error(StatusCode::CONFLICT, "this hub keeps no files");
    };
    // The disk work stays off the async threads and outside the hub lock.
    let stored = tokio::task::spawn_blocking(move || store(&dir, &body)).await;
    match stored.unwrap_or_else(|e| Err(Reject::Internal(e.to_string()))) {
        Ok(file) => {
            let name = files::clean_name(&q.name);
            let marker = files::marker(&name, &file);
            Json(json!({ "file": file, "name": name, "marker": marker })).into_response()
        }
        Err(r) => reject(r),
    }
}

#[derive(Deserialize)]
pub(super) struct Fetcher {
    host: String,
}

/// `GET /files?host=`: a host says it brings the files a tell names to its agents.
pub(super) async fn get_fetcher(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Query(q): Query<Fetcher>,
) -> Response {
    let may = match &scope {
        Scope::Shared(_) => true,
        Scope::Host(h) => *h == q.host,
        Scope::Agents(_) => false,
    };
    if !may {
        return error(StatusCode::FORBIDDEN, "only a host says this of itself");
    }
    let mut hub = hub.lock().unwrap();
    hub.fetchers.insert(q.host, Instant::now());
    Json(json!({})).into_response()
}

/// `GET /files/{file}`: one file's bytes, for the host or agent a tell named it to. Served as
/// text or a picture, never as a page.
pub(super) async fn get_file(
    AxState(hub): AxState<Shared>,
    AxPath(file): AxPath<String>,
) -> Response {
    let dir = hub.lock().unwrap().files.clone();
    let missing = || error(StatusCode::NOT_FOUND, "no such file");
    let Some(dir) = dir.filter(|d| files::here(d, &file)) else {
        return missing();
    };
    let Ok(bytes) = tokio::fs::read(dir.join(&file)).await else {
        return missing();
    };
    let ty = match file.ends_with(".txt") {
        true => "text/plain; charset=utf-8",
        false => super::image_type(&file),
    };
    (
        [
            (header::CONTENT_TYPE, ty),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; sandbox",
            ),
        ],
        bytes,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::{Miss, bring};
    use crate::hub::{Tokens, scoped_router};
    use crate::store::Store;
    use crate::sweep::roomy_fs;

    async fn serving(dir: &Path) -> (String, tempfile::TempDir) {
        let tokens = tempfile::tempdir().unwrap();
        let table = tokens.path().join("hub-tokens");
        std::fs::write(&table, "agent:h agent\nhost:h box\n").unwrap();
        let tokens_loaded = Tokens::load("tok".into(), &table).unwrap();
        let hub = Hub::new(Store::memory().unwrap())
            .unwrap()
            .with_files(dir.join("files"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = scoped_router(hub, tokens_loaded);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, tokens)
    }

    #[tokio::test]
    async fn only_the_operators_own_page_uploads_and_any_fleet_token_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let (base, _tokens) = serving(dir.path()).await;
        let http = reqwest::Client::new();
        let post = |token: &str, origin: &str, body: Vec<u8>| {
            http.post(format!("{base}/files?name=a%5D%0A.html"))
                .bearer_auth(token)
                .header("origin", origin)
                .body(body)
                .send()
        };
        let page = b"<html><script>x()</script>".to_vec();
        for (token, origin, body, status) in [
            ("nope", base.as_str(), page.clone(), 401),
            ("agent", base.as_str(), page.clone(), 403),
            ("box", base.as_str(), page.clone(), 403),
            ("tok", "http://elsewhere.example", page.clone(), 403),
            ("tok", base.as_str(), vec![0, 1], 400),
            (
                "tok",
                base.as_str(),
                vec![b'a'; files::MAX_FILE_BYTES + 1],
                413,
            ),
        ] {
            let got = post(token, origin, body).await.unwrap();
            assert_eq!(got.status(), status, "{token} {origin}");
        }
        let ok = post("tok", &base, page.clone()).await.unwrap();
        assert_eq!(ok.status(), 200);
        let ok: serde_json::Value = ok.json().await.unwrap();
        let file = ok["file"].as_str().unwrap();
        assert!(file.ends_with(".txt"), "{file}");
        assert_eq!(ok["marker"], files::marker("a_.html", file));
        let got = http
            .get(format!("{base}/files/{file}"))
            .bearer_auth("agent")
            .send()
            .await
            .unwrap();
        assert_eq!(got.headers()["content-type"], "text/plain; charset=utf-8");
        assert_eq!(got.headers()["x-content-type-options"], "nosniff");

        // The host's and the CLI's bring, against this hub.
        let client = crate::client::Client::new(&base, "agent".into(), dir.path().join("spool"));
        let here = dir.path().join("received");
        let now = chrono::Utc::now();
        bring(&client, &here, file, roomy_fs, now).await.unwrap();
        assert_eq!(std::fs::read(here.join(file)).unwrap(), page);
        let never = files::new_name("png");
        assert_eq!(
            bring(&client, &here, &never, roomy_fs, now).await,
            Err(Miss::Gone("the hub no longer has it"))
        );
    }

    #[test]
    fn a_send_is_refused_unless_the_file_is_here_and_the_recipients_host_brings_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut hub = Hub::new(Store::memory().unwrap())
            .unwrap()
            .with_files(dir.path().to_path_buf());
        let to = ["agent:far/s/coordinator"];
        assert!(hub.check_files("no file", &to).is_ok());
        let file = store(dir.path(), b"words").unwrap();
        let text = files::marker("a.txt", &file);
        let said = |r: Result<(), Reject>| match r {
            Err(Reject::BadRequest(m) | Reject::Conflict(m)) => m,
            other => panic!("{other:?}"),
        };
        assert!(said(hub.check_files(&text, &to)).contains("cannot take files"));
        hub.fetchers.insert("far".into(), Instant::now());
        assert!(hub.check_files(&text, &to).is_ok());
        let many = text.repeat(files::MAX_FILES_PER_MESSAGE + 1);
        assert!(said(hub.check_files(&many, &to)).contains("at most 8 files"));
        let gone = files::marker("b", &files::new_name("txt"));
        assert!(said(hub.check_files(&gone, &to)).contains("attach it again"));
    }
}
