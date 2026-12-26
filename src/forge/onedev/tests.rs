//! Against a server that answers as OneDev 17.2.13 did.

use std::sync::{Arc, Mutex};

use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::IntoResponse;

use super::*;

/// What the server answers for a path and query, and what it was asked: `(path, authorization)`.
type Asked = Arc<Mutex<Vec<(String, String)>>>;

async fn serve(answer: fn(&str) -> (u16, &'static str)) -> (String, Asked) {
    let asked: Asked = Default::default();
    let seen = asked.clone();
    let app = axum::Router::new().fallback(move |r: Request| {
        let seen = seen.clone();
        async move {
            let auth = r.headers().get("authorization");
            let auth = auth.and_then(|v| v.to_str().ok()).unwrap_or_default();
            let at = r.uri().to_string();
            seen.lock().unwrap().push((at.clone(), auth.to_string()));
            let (status, body) = answer(&at);
            let status = StatusCode::from_u16(status).unwrap();
            if status.is_redirection() {
                return (status, [("location", body)]).into_response();
            }
            (status, body).into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (url, asked)
}

fn signed_in(at: &str) -> (u16, &'static str) {
    if at == "/~api/users/me" {
        (200, r#"{"id":1,"name":"robot","type":"ORDINARY"}"#)
    } else if at.starts_with("/~api/projects?") && at.contains("team%2Fapp") {
        (
            200,
            r#"[{"id":2,"parentId":1,"name":"app","path":"team/app"}]"#,
        )
    } else if at.starts_with("/~api/projects?") {
        (200, "[ ]")
    } else if at == "/~api/repositories/2/default-branch" {
        (200, "base")
    } else {
        (404, "HTTP 404 Not Found")
    }
}

fn server(url: &str, dir: &Path, token: &str) -> Server {
    let file = dir.join("token");
    std::fs::write(&file, token).unwrap();
    Server::new(url, file.to_str().unwrap(), None).unwrap()
}

#[tokio::test]
async fn a_signed_in_read_finds_the_project_and_its_default_branch() {
    let (url, asked) = serve(signed_in).await;
    let dir = tempfile::tempdir().unwrap();
    let s = server(&format!("{url}/team/app.git"), dir.path(), "tok123\n");
    let found = s.check().await.unwrap();
    assert_eq!(found.user, "robot");
    assert_eq!(found.default_branch.as_deref(), Some("base"));
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 3, "{asked:?}");
    assert!(asked.iter().all(|(_, a)| a == "Bearer tok123"), "{asked:?}");

    let gone = server(&format!("{url}/team/nope"), dir.path(), "tok123");
    let e = format!("{:#}", gone.check().await.unwrap_err());
    assert!(e.contains("shows robot no project team/nope"), "{e}");
}

#[tokio::test]
async fn an_empty_repository_has_no_default_branch() {
    let (url, _) = serve(|at| match at {
        "/~api/repositories/2/default-branch" => (204, ""),
        _ => signed_in(at),
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let s = server(&format!("{url}/team/app"), dir.path(), "t");
    assert_eq!(s.check().await.unwrap().default_branch, None);
}

#[tokio::test]
async fn a_refused_token_is_said_without_the_token() {
    let (url, _) = serve(|_| (401, "Invalid account or incorrect credentials")).await;
    let dir = tempfile::tempdir().unwrap();
    let s = server(&format!("{url}/team/app"), dir.path(), "secret-value");
    let e = format!("{:#}", s.check().await.unwrap_err());
    assert!(e.contains("refuses the token in"), "{e}");
    assert!(!e.contains("secret-value"), "{e}");
}

#[tokio::test]
async fn a_redirect_is_not_followed_so_the_token_stays_with_its_server() {
    let (other, elsewhere) = serve(signed_in).await;
    static TO: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TO.set(format!("{other}/~api/users/me")).unwrap();
    let (url, _) = serve(|_| (302, TO.get().unwrap())).await;
    let dir = tempfile::tempdir().unwrap();
    let s = server(&format!("{url}/team/app"), dir.path(), "t");
    let e = format!("{:#}", s.check().await.unwrap_err());
    assert!(e.contains("302"), "{e}");
    assert!(elsewhere.lock().unwrap().is_empty());
}

#[test]
fn an_address_that_could_leak_the_token_is_refused() {
    let new = |url: &str, file: &str| Server::new(url, file, Some(Path::new("/h")));
    for (url, why) in [
        ("http://git.example/team/app", "in clear"),
        ("https://me:pw@git.example/team/app", "user or a password"),
        ("ssh://git.example/team/app", "not https"),
        ("https://git.example/", "names no project"),
        ("https://git.example/a%22b", "names no project"),
        ("https://git.example/team/app?x=1", "query"),
    ] {
        let e = format!("{:#}", new(url, "/t").unwrap_err());
        assert!(e.contains(why), "{url}: {e}");
        assert!(!e.contains("pw@"), "{e}");
    }
    for url in [
        "https://git.example/team/app",
        "http://localhost:6610/team/app",
        "http://[::1]/app",
    ] {
        assert!(new(url, "~/t").is_ok(), "{url}");
    }
    assert_eq!(
        new("https://git.example/app", "~/a/t")
            .unwrap()
            .token_file(),
        Path::new("/h/a/t")
    );
    assert!(new("https://git.example/app", "token").is_err());
}

/// The server answers a sign-in only once both repositories have asked, so one asked after the
/// other would never be answered.
#[tokio::test]
async fn doctor_asks_the_repositories_at_the_same_time() {
    let both = Arc::new(tokio::sync::Barrier::new(2));
    let app = axum::Router::new().fallback(move |r: Request| {
        let both = both.clone();
        async move {
            if r.uri() == "/~api/users/me" {
                both.wait().await;
            }
            let (status, body) = signed_in(&r.uri().to_string());
            (StatusCode::from_u16(status).unwrap(), body)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let dir = tempfile::tempdir().unwrap();
    server(&format!("{url}/team/app"), dir.path(), "t");
    let token = dir.path().join("token");
    let entry = |name: &str| {
        format!(
            "[forge.\"{name}\"]\nkind = \"onedev\"\nurl = \"{url}/team/app\"\ntoken_file = {token:?}\n"
        )
    };
    std::fs::write(
        dir.path().join("fleet.toml"),
        entry("o/one") + &entry("o/two"),
    )
    .unwrap();
    let found = crate::forge::onedev_findings(dir.path()).await;
    let answered = found.iter().filter(|(broken, ..)| !broken).count();
    assert_eq!(answered, 2, "{found:?}");
}
