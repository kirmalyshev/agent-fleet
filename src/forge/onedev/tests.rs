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

/// The answers of a server with a passing, a failing and a conflicting pull request, shortened.
fn pulls(at: &str) -> (u16, &'static str) {
    if at == "/~api/users/me" {
        (200, r#"{"id":1,"name":"robot"}"#)
    } else if at.starts_with("/~api/pulls?") {
        (
            200,
            r#"[{"id":7,"number":3,"title":"change conf","sourceBranch":"conf","targetBranch":"base","workInProgress":false},
                {"id":6,"number":2,"title":"change bad","sourceBranch":"bad","targetBranch":"base","workInProgress":true},
                {"id":5,"number":1,"title":"change feat","sourceBranch":"feat","targetBranch":"base","workInProgress":false}]"#,
        )
    } else if at == "/~api/pulls/7/merge-preview" {
        (
            200,
            r#"{"headCommitHash":"c3","mergeCommitHash":null,"failure":{"cause":"MERGE_CONFLICT","paths":["same"]}}"#,
        )
    } else if at == "/~api/pulls/6/merge-preview" {
        (
            200,
            r#"{"headCommitHash":"b2","mergeCommitHash":"m2","failure":null}"#,
        )
    } else if at == "/~api/pulls/5/merge-preview" {
        (
            200,
            r#"{"headCommitHash":"a1","mergeCommitHash":"m1","failure":null}"#,
        )
    } else if at.starts_with("/~api/builds?") && at.contains("m1") {
        // Run again: the newer of one job's builds is the check.
        (
            200,
            r#"[{"id":13,"number":3,"jobName":"check","status":"SUCCESSFUL"},
                {"id":11,"number":1,"jobName":"check","status":"FAILED"}]"#,
        )
    } else if at == "/~api/builds/13/params" || at == "/~api/builds/11/params" {
        (200, r#"[{"name":"kind","value":"red"}]"#)
    } else if at.starts_with("/~api/builds?") {
        (
            200,
            r#"[{"number":4,"jobName":"check","status":"FAILED"},
                {"number":5,"jobName":"lint","status":"WAITING"}]"#,
        )
    } else {
        (404, "HTTP 404 Not Found")
    }
}

#[tokio::test]
async fn the_open_pull_requests_carry_conflicts_and_the_newest_build_of_each_job() {
    let (url, asked) = serve(pulls).await;
    let dir = tempfile::tempdir().unwrap();
    let s = server(&format!("{url}/team/app"), dir.path(), "t");
    let prs = s.open_prs(true).await.unwrap();
    let health: Vec<_> = prs
        .iter()
        .map(|p| (p.number, p.draft, crate::prs::health(p)))
        .collect();
    use crate::prs::Health;
    assert_eq!(
        health,
        [
            (3, false, Health::Conflict),
            (2, true, Health::Failing),
            (1, false, Health::Ok)
        ]
    );
    assert_eq!(prs[2].url, format!("{url}/team/app/~pulls/1"));
    assert_eq!(
        (prs[2].head.as_str(), prs[2].branch.as_str()),
        ("a1", "feat")
    );
    let asked = asked.lock().unwrap();
    let list = &asked
        .iter()
        .find(|(a, _)| a.starts_with("/~api/pulls?"))
        .unwrap()
        .0;
    assert!(list.contains("submitted+by+%22robot%22"), "{list}");
    assert!(
        !asked.iter().any(|(a, _)| a.contains("c3")),
        "no builds of a conflict"
    );
}

#[test]
fn a_build_still_to_end_or_of_an_unknown_status_is_not_passed() {
    for status in ["WAITING", "PENDING", "RUNNING", "SOMETHING_NEW"] {
        let c = check("j", &serde_json::json!({ "status": status }));
        assert_eq!(c.conclusion, None, "{status}");
        assert_eq!(c.status.as_deref(), Some("IN_PROGRESS"), "{status}");
    }
}

/// One job with an older failed and a newer passed build on one commit, each with its
/// parameters.
fn two_builds(at: &str, red: &'static str, green: &'static str) -> (u16, &'static str) {
    if at.starts_with("/~api/pulls?") {
        (
            200,
            r#"[{"id":5,"number":1,"title":"t","sourceBranch":"feat"}]"#,
        )
    } else if at == "/~api/pulls/5/merge-preview" {
        (200, r#"{"headCommitHash":"a1","mergeCommitHash":"m1"}"#)
    } else if at.starts_with("/~api/builds?") {
        (
            200,
            r#"[{"id":4,"number":4,"jobName":"check","status":"SUCCESSFUL"},
                {"id":2,"number":1,"jobName":"check","status":"FAILED"}]"#,
        )
    } else if at == "/~api/builds/4/params" {
        (200, green)
    } else if at == "/~api/builds/2/params" {
        (200, red)
    } else {
        (404, "HTTP 404 Not Found")
    }
}

async fn health_of(answer: fn(&str) -> (u16, &'static str)) -> crate::prs::Health {
    let (url, _) = serve(answer).await;
    let dir = tempfile::tempdir().unwrap();
    let s = server(&format!("{url}/team/app"), dir.path(), "t");
    crate::prs::health(&s.open_prs(false).await.unwrap()[0])
}

#[tokio::test]
async fn a_red_parameter_set_is_not_hidden_by_a_newer_passed_one() {
    let health = health_of(|at| {
        two_builds(
            at,
            r#"[{"name":"kind","type":"Text","value":"red"}]"#,
            r#"[{"name":"kind","type":"Text","value":"green"}]"#,
        )
    });
    assert_eq!(health.await, crate::prs::Health::Failing);
}

#[tokio::test]
async fn values_that_are_no_string_are_told_apart() {
    let null = health_of(|at| {
        two_builds(
            at,
            r#"[{"name":"kind","type":"Text","value":null}]"#,
            r#"[{"name":"kind","type":"Text","value":""}]"#,
        )
    });
    assert_eq!(null.await, crate::prs::Health::Failing);
    let lists = health_of(|at| {
        two_builds(
            at,
            r#"[{"name":"kind","type":"Choice","value":["a"]}]"#,
            r#"[{"name":"kind","type":"Choice","value":["b"]}]"#,
        )
    });
    assert_eq!(lists.await, crate::prs::Health::Failing);
}

/// The server answers every secret as `*****` (`BuildParam.getMaskedValue`).
#[tokio::test]
async fn builds_with_a_secret_parameter_never_hide_each_other() {
    let health = health_of(|at| {
        let masked = r#"[{"name":"key","type":"Secret","value":"*****"}]"#;
        two_builds(at, masked, masked)
    });
    assert_eq!(health.await, crate::prs::Health::Failing);
}
