//! The board's fonts as files of their own (#2293), at a path with a hash of their bytes: a browser
//! keeps one for good, and a new build of the page loads only a font that changed.

use std::sync::LazyLock;

use axum::extract::Path;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

use super::{FNV_START, fnv1a};

/// Built from `web/` and committed with the page, which names each path (`web/vite.config.ts`).
const FONTS: [(&str, &[u8]); 3] = [
    (
        "figtree",
        include_bytes!(concat!(
            env!("AGENT_FLEET_PAGE_DIR"),
            "/board-font-figtree.woff2"
        )),
    ),
    (
        "mono",
        include_bytes!(concat!(
            env!("AGENT_FLEET_PAGE_DIR"),
            "/board-font-mono.woff2"
        )),
    ),
    (
        "mono-cyrillic",
        include_bytes!(concat!(
            env!("AGENT_FLEET_PAGE_DIR"),
            "/board-font-mono-cyrillic.woff2"
        )),
    ),
];

static SERVED: LazyLock<[(String, &[u8]); 3]> = LazyLock::new(|| {
    FONTS.map(|(name, bytes)| {
        let file = format!("{name}-{:016x}.woff2", fnv1a(FNV_START, bytes));
        (file, bytes)
    })
});

/// Open like the page: no data.
pub(super) async fn board_font(Path(file): Path<String>) -> Response {
    let Some((_, bytes)) = SERVED.iter().find(|(served, _)| *served == file) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let headers = [
        (header::CONTENT_TYPE, "font/woff2"),
        (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
    ];
    (headers, *bytes).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_font_the_page_names_is_served_to_be_kept() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().route("/board/font/{file}", axum::routing::get(board_font));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let page = super::super::BOARD;
        for (file, bytes) in SERVED.iter() {
            let path = format!("/board/font/{file}");
            assert!(
                page.contains(&format!("url({path})"))
                    || page.contains(&format!("url(\"{path}\")")),
                "the page was built with other fonts: {path}"
            );
            let got = reqwest::get(format!("{base}{path}")).await.unwrap();
            assert_eq!(got.status(), 200);
            assert_eq!(got.headers()[header::CONTENT_TYPE], "font/woff2");
            assert_eq!(
                got.headers()[header::CACHE_CONTROL],
                "public, max-age=31536000, immutable"
            );
            assert_eq!(got.bytes().await.unwrap(), *bytes);
        }
        assert_eq!(page.matches("/board/font/").count(), 7);
        assert!(!page.contains("data:font"), "a font is still in the page");
        let other = format!("{base}/board/font/mono-0000000000000000.woff2");
        assert_eq!(reqwest::get(other).await.unwrap().status(), 404);
    }
}
