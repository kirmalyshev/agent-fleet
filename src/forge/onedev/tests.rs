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
    let found = crate::forge::server_findings(dir.path(), None).await;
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

/// A server that keeps what is written to it. `answers` is what it says to a write, and `keeps`
/// whether the write is done all the same.
struct Held {
    head: &'static str,
    pulls: Vec<serde_json::Value>,
    comments: Vec<serde_json::Value>,
    posts: usize,
    asked: Vec<String>,
    answers: u16,
    keeps: bool,
}

impl Held {
    fn new(answers: u16, keeps: bool) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            head: "abc",
            pulls: Vec::new(),
            comments: Vec::new(),
            posts: 0,
            asked: Vec::new(),
            answers,
            keeps,
        }))
    }
}

async fn writable(held: Arc<Mutex<Held>>) -> (Server, tempfile::TempDir) {
    let app = axum::Router::new().fallback(move |r: Request| {
        let held = held.clone();
        async move {
            let at = r.uri().to_string();
            let post = r.method() == "POST";
            let body = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
            let mut held = held.lock().unwrap();
            held.asked.push(at.clone());
            let (status, answer) = if post {
                held.posts += 1;
                let mut sent: serde_json::Value = serde_json::from_slice(&body).unwrap();
                if held.keeps && at == "/~api/pulls" {
                    sent["id"] = 7.into();
                    sent["number"] = 3.into();
                    held.pulls.push(sent);
                } else if held.keeps {
                    held.comments.push(sent);
                }
                (held.answers, "the server's words".to_string())
            } else if at == "/~api/users/me" {
                (200, r#"{"id":1,"name":"robot"}"#.into())
            } else if at.starts_with("/~api/projects?") {
                (200, r#"[{"id":2}]"#.into())
            } else if at == "/~api/repositories/2/branches/feat/a%23b" {
                (200, format!(r#"{{"commitHash":"{}"}}"#, held.head))
            } else if at == "/~api/repositories/2/default-branch" {
                (200, "base".into())
            } else if at.starts_with("/~api/pulls?") {
                (200, serde_json::Value::from(held.pulls.clone()).to_string())
            } else if at == "/~api/pulls/7/comments" {
                (
                    200,
                    serde_json::Value::from(held.comments.clone()).to_string(),
                )
            } else {
                (404, "Branch not found".into())
            };
            (axum::http::StatusCode::from_u16(status).unwrap(), answer)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let server = server(&format!("http://{at}/team/app"), dir.path(), "t");
    (server, dir)
}

async fn open(server: &Server, head: &str) -> anyhow::Result<Opened> {
    server.open("feat/a#b", head, "title", None, None).await
}

#[tokio::test]
async fn one_branch_gets_one_pull_request() {
    let held = Held::new(200, true);
    let (s, _dir) = writable(held.clone()).await;
    let first = open(&s, "abc").await.unwrap();
    assert!(
        !first.existed && first.url.ends_with("/team/app/~pulls/3"),
        "{first:?}"
    );
    assert_eq!(first.target, "base");
    let again = open(&s, "abc").await.unwrap();
    assert!(again.existed && again.url == first.url, "{again:?}");
    assert!(held.lock().unwrap().asked.iter().any(|a| {
        a.starts_with("/~api/pulls?") && a.contains("Source+Branch%22+is+%22feat%2Fa%23b")
    }));
    assert_eq!(held.lock().unwrap().posts, 1);
}

#[tokio::test]
async fn a_head_the_server_does_not_have_opens_nothing() {
    let held = Held::new(200, true);
    let (s, _dir) = writable(held.clone()).await;
    let e = format!("{:#}", open(&s, "def").await.unwrap_err());
    assert!(e.contains("at abc on the server and at def here"), "{e}");
    let gone = s.open("other", "abc", "t", None, None).await.unwrap_err();
    assert!(
        format!("{gone:#}").contains("has no branch other"),
        "{gone:#}"
    );
    assert_eq!(held.lock().unwrap().posts, 0);
}

#[tokio::test]
async fn a_lost_answer_is_looked_into_and_never_sent_again() {
    for keeps in [true, false] {
        let held = Held::new(500, keeps);
        let (s, _dir) = writable(held.clone()).await;
        let made = open(&s, "abc").await;
        if let Err(e) = &made {
            assert!(format!("{e:#}").contains("may still be making it"), "{e:#}");
        }
        assert_eq!(made.is_ok(), keeps, "{made:?}");
        assert_eq!(held.lock().unwrap().posts, 1);
    }
    for keeps in [true, false] {
        let held = Held::new(500, keeps);
        let pull = serde_json::json!({"id": 7, "number": 3});
        held.lock().unwrap().pulls.push(pull);
        // The same words from before prove nothing.
        let before = serde_json::json!({"userId": 1, "content": "fine"});
        held.lock().unwrap().comments.push(before);
        let (s, _dir) = writable(held.clone()).await;
        let said = s.comment(3, "fine").await;
        if let Err(e) = &said {
            assert!(format!("{e:#}").contains("may still arrive"), "{e:#}");
        }
        assert_eq!(said.is_ok(), keeps, "{said:?}");
        assert_eq!(held.lock().unwrap().posts, 1);
    }
}

#[tokio::test]
async fn a_refusal_comes_with_the_servers_words_and_without_the_token() {
    for status in [401, 406] {
        let held = Held::new(status, false);
        let (s, _dir) = writable(held.clone()).await;
        let e = format!("{:#}", open(&s, "abc").await.unwrap_err());
        assert!(!e.contains("lost"), "{e}");
    }
    let held = Held::new(401, false);
    let (s, _dir) = writable(held.clone()).await;
    let e = format!("{:#}", open(&s, "abc").await.unwrap_err());
    assert!(e.contains("refuses the token in"), "{e}");
    let held = Held::new(406, false);
    let (s, _dir) = writable(held.clone()).await;
    let e = format!("{:#}", open(&s, "abc").await.unwrap_err());
    assert!(
        e.contains("406") && e.ends_with(": the server's words"),
        "{e}"
    );
    let pull = serde_json::json!({"id": 7, "number": 3});
    held.lock().unwrap().pulls.push(pull);
    let e = format!("{:#}", s.comment(4, "x").await.unwrap_err());
    assert!(e.contains("there is no pull request"), "{e}");
}

/// The mask alone says it was a secret.
#[tokio::test]
async fn a_masked_value_of_another_type_is_like_no_other_too() {
    let health = health_of(|at| {
        let masked = r#"[{"name":"key","type":"Text","value":"*****"}]"#;
        two_builds(at, masked, masked)
    });
    assert_eq!(health.await, crate::prs::Health::Failing);
}

/// Pull request 2 of the project: two updates, listed here newest first, and a branch that a
/// push has moved past them.
fn one_pull(at: &str) -> (u16, &'static str) {
    if at.starts_with("/~api/pulls?") && at.contains("%222%22") {
        (
            200,
            r#"[{"id":7,"number":2,"status":"OPEN","sourceProjectId":2,"sourceBranch":"feat"}]"#,
        )
    } else if at == "/~api/repositories/2/branches/feat" {
        (200, r#"{"refName":"refs/heads/feat","commitHash":"cccc"}"#)
    } else if at.starts_with("/~api/pulls?") && at.contains("%223%22") {
        (
            200,
            r#"[{"id":8,"number":3,"status":"MERGED","targetBranch":"base"}]"#,
        )
    } else if at == "/~api/pulls/8/updates" {
        (200, r#"[{"id":5,"headCommitHash":"dddd"}]"#)
    } else if at.starts_with("/~api/pulls?") {
        (200, "[ ]")
    } else if at == "/~api/pulls/7/updates" {
        (
            200,
            r#"[{"id":12,"headCommitHash":"bbbb"},{"id":4,"headCommitHash":"aaaa"}]"#,
        )
    } else {
        signed_in(at)
    }
}

#[tokio::test]
async fn one_pull_request_is_read_by_the_projects_number() {
    let (url, asked) = serve(one_pull).await;
    let dir = tempfile::tempdir().unwrap();
    let s = server(&format!("{url}/team/app"), dir.path(), "t");
    assert!(s.pr_open(2).await.unwrap());
    assert!(!s.pr_open(3).await.unwrap());
    let of = s.pr_commits(2).await.unwrap();
    assert_eq!((of.head.as_str(), of.cut), ("cccc", false));
    // `aaaa` and `bbbb` were heads once: a force push may have thrown them away.
    assert_eq!(of.commits, ["cccc"]);
    assert!(s.ended_pr("team/app", 2).await.unwrap().is_none());
    let first = asked.lock().unwrap()[0].0.clone();
    assert!(first.contains("team%2Fapp"), "{first}");

    let e = format!("{:#}", s.pr_open(9).await.unwrap_err());
    assert!(e.contains("shows no pull request team/app#9"), "{e}");
    assert!(e.contains("may not read that project's code"), "{e}");
}

#[tokio::test]
async fn a_number_and_a_project_the_server_has_not_are_told_apart() {
    let (url, _) = serve(one_pull).await;
    let dir = tempfile::tempdir().unwrap();
    let s = server(&format!("{url}/team/app"), dir.path(), "t");
    assert_eq!(s.not_a_pr(2).await, None);
    assert_eq!(s.not_a_pr(9).await, Some(crate::forge::NotAPr::Number));
    let gone = server(&format!("{url}/team/nope"), dir.path(), "t");
    assert_eq!(gone.not_a_pr(2).await, None, "the fake lists it");
    assert_eq!(
        gone.not_a_pr(9).await,
        Some(crate::forge::NotAPr::Repository)
    );
}

#[tokio::test]
async fn a_server_that_refuses_is_no_answer_about_a_pull_request() {
    let (url, _) = serve(|_| (500, "boom")).await;
    let dir = tempfile::tempdir().unwrap();
    let s = server(&format!("{url}/team/app"), dir.path(), "t");
    assert!(s.pr_open(2).await.is_err());
    assert_eq!(s.not_a_pr(2).await, None);
}

#[tokio::test]
async fn a_merged_pull_request_is_said_so_at_its_last_head() {
    let (url, _) = serve(one_pull).await;
    let dir = tempfile::tempdir().unwrap();
    let s = server(&format!("{url}/team/app"), dir.path(), "t");
    let ended = s.ended_pr("team/app", 3).await.unwrap().unwrap();
    assert_eq!(ended.state.state, crate::event::PrPhase::Merged);
    assert_eq!(ended.state.head.as_deref(), Some("dddd"));
    assert_eq!(ended.pr.base, "base");
}
