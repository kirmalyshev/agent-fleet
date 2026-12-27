//! The page's modules (#2090): files the binary embeds, served under one path that names the build,
//! so a browser keeps them, their compiled code with them, and never asks again. The names in the
//! repository are plain; the hash is made here and written into the page.

use std::sync::LazyLock;

use axum::extract::Path;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

use super::{FNV_START, Page, fnv1a};

/// Each file the build gives (web/vite.config.ts, `CHUNKS`). They import one another by relative
/// name, so none needs rewriting.
const FILES: [(&str, &str); 4] = [
    (
        "main.js",
        include_str!(concat!(env!("AGENT_FLEET_PAGE_DIR"), "/board-app/main.js")),
    ),
    (
        "tabs.js",
        include_str!(concat!(env!("AGENT_FLEET_PAGE_DIR"), "/board-app/tabs.js")),
    ),
    (
        "term.js",
        include_str!(concat!(env!("AGENT_FLEET_PAGE_DIR"), "/board-app/term.js")),
    ),
    (
        "rolldown-runtime.js",
        include_str!(concat!(
            env!("AGENT_FLEET_PAGE_DIR"),
            "/board-app/rolldown-runtime.js"
        )),
    ),
];

/// One hash of all of them: they are one build.
pub(super) static BUILD: LazyLock<String> = LazyLock::new(|| {
    let hash = FILES.iter().fold(FNV_START, |hash, (name, text)| {
        fnv1a(fnv1a(hash, name.as_bytes()), text.as_bytes())
    });
    format!("{hash:016x}")
});

static PAGES: LazyLock<[Page; 4]> = LazyLock::new(|| FILES.map(|(_, text)| Page::new(text)));

/// Open like the page: no data. Another build's hash is not found: the page then says to reload.
pub(super) async fn app_file(
    Path((build, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let Some(at) = FILES.iter().position(|(n, _)| *n == name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if build != *BUILD {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut response = PAGES[at].send(&headers, "text/javascript; charset=utf-8");
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::FILES;

    /// A chunk the build stops giving stays in the repository until someone removes it.
    #[test]
    fn the_built_directory_holds_the_embedded_files_and_no_other() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/board-app");
        let mut held: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .collect();
        held.sort();
        let mut named: Vec<&str> = FILES.iter().map(|(name, _)| *name).collect();
        named.sort_unstable();
        assert_eq!(held, named);
    }
}
