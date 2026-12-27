use std::io::{BufRead as _, BufReader, Write as _};
use std::sync::{Arc, Mutex};

use serde_json::json;

use super::*;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

/// A stand-in that answers as a GitLab does, and notes each request line.
fn server() -> (Server, Arc<Mutex<Vec<String>>>, tempfile::TempDir) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/group/app", listener.local_addr().unwrap());
    let asked: Arc<Mutex<Vec<String>>> = Default::default();
    let seen = asked.clone();
    std::thread::spawn(move || {
        for mut c in listener.incoming().flatten() {
            let mut lines = BufReader::new(c.try_clone().unwrap()).lines();
            let first = lines.next().and_then(Result::ok).unwrap_or_default();
            while lines
                .next()
                .and_then(Result::ok)
                .is_some_and(|l| !l.is_empty())
            {}
            seen.lock().unwrap().push(first.clone());
            let at = first.split(' ').nth(1).unwrap_or_default();
            let body = if at == "/api/v4/user" {
                json!({"username": "robot"})
            } else if at == "/api/v4/projects/group%2Fapp" {
                json!({"default_branch": "base", "merge_method": "ff", "squash_option": "always"})
            } else if at.starts_with("/api/v4/projects/group%2Fapp/merge_requests?") {
                json!([
                    {"iid": 3, "title": "t", "source_branch": "feat", "target_branch": "base",
                     "sha": SHA, "draft": false, "merge_status": "can_be_merged",
                     "source_project_id": 1, "target_project_id": 1},
                    {"iid": 4, "title": "fork", "source_branch": "f", "target_branch": "base",
                     "sha": SHA, "has_conflicts": true,
                     "source_project_id": 9, "target_project_id": 1},
                ])
            } else if at.contains("/statuses?") {
                json!([
                    {"name": "a", "status": "success"},
                    {"name": "flaky", "status": "failed", "allow_failure": true},
                    {"name": "by_hand", "status": "manual", "allow_failure": true},
                    {"name": "gate", "status": "manual", "allow_failure": false},
                    {"name": "new", "status": "something_new"},
                ])
            } else {
                json!(null)
            };
            let body = body.to_string();
            let _ = write!(
                c,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "test").unwrap();
    let server = Server::new(&url, token.to_str().unwrap(), None).unwrap();
    (server, asked, dir)
}

#[tokio::test]
async fn the_check_says_what_a_merge_by_the_fleet_will_not_do() {
    let (server, _, _dir) = server();
    let found = server.check().await.unwrap();
    assert_eq!(found.user, "robot");
    assert_eq!(found.default_branch.as_deref(), Some("base"));
    assert_eq!(
        found.cannot,
        ["it requires squash", "it merges by fast-forward only"]
    );
}

#[tokio::test]
async fn a_red_job_the_pipeline_passes_without_is_red_and_a_forks_builds_are_unknown() {
    let (server, asked, _dir) = server();
    let prs = server.open_prs(false).await.unwrap();
    assert_eq!((prs[0].number, prs[0].mergeable.as_str()), (3, "MERGEABLE"));
    assert!(prs[0].url.ends_with("/group/app/-/merge_requests/3"));
    let checks: Vec<_> = prs[0]
        .checks
        .as_ref()
        .unwrap()
        .iter()
        .map(|c| (c.name.as_deref().unwrap(), c.conclusion.as_deref()))
        .collect();
    assert_eq!(
        checks,
        [
            ("a", Some("SUCCESS")),
            ("flaky", Some("FAILURE")),
            ("gate", None),
            ("new", None),
        ]
    );
    assert_eq!(prs[1].mergeable, "CONFLICTING");
    assert!(prs[1].checks.is_none());
    // Reading asks, and changes nothing.
    assert!(asked.lock().unwrap().iter().all(|a| a.starts_with("GET ")));
}

#[test]
fn the_token_never_goes_to_another_machine_in_clear() {
    let err = Server::new("http://git.example.com/a/b", "/t", None).unwrap_err();
    assert!(err.to_string().contains("in clear"), "{err}");
}

/// Whatever a server answers, the token is in no error: not where it says the token back.
#[tokio::test]
async fn a_server_that_says_the_token_back_gets_it_into_no_error() {
    const SECRET: &str = "glpat-0123456789abcdefghij";
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/group/app", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let statuses = [
            "401 Unauthorized",
            "403 Forbidden",
            "429 Too Many",
            "200 OK",
        ];
        for (mut c, status) in listener.incoming().flatten().zip(statuses) {
            let lines = BufReader::new(c.try_clone().unwrap()).lines();
            lines
                .map_while(Result::ok)
                .take_while(|l| !l.is_empty())
                .count();
            let body = format!("no: {SECRET}");
            let _ = write!(
                c,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, SECRET).unwrap();
    let server = Server::new(&url, token.to_str().unwrap(), None).unwrap();
    for status in ["401", "403", "429", "200"] {
        let err = format!("{:#} {server:?}", server.check().await.unwrap_err());
        assert!(!err.contains("0123456789"), "{status}: {err}");
    }
}

#[test]
fn no_line_of_a_text_is_a_command_of_gitlabs() {
    use super::writes::inert;
    assert_eq!(
        inert("see /etc\n/merge\n  /close\n\t/approve now\nfine"),
        "see /etc\n\\/merge\n  \\/close\n\t\\/approve now\nfine"
    );
    // At the start, in a quote, in a code block, after a carriage return alone.
    for said in [
        "/merge\ntext",
        "> /merge\n/close",
        ">>>\n/merge\n>>>",
        "```\n/merge\n```",
        "~~~\r\n  /close\r\n~~~",
        "x\r/approve",
        "\n\n/merge",
    ] {
        let sent = inert(said);
        let lines = sent.split(['\n', '\r']);
        assert!(
            lines.clone().all(|l| !l.trim_start().starts_with('/')),
            "{said:?} -> {sent:?}"
        );
        // Nothing but the added backslashes differs.
        assert_eq!(sent.replace("\\/", "/"), said);
    }
}

/// A stand-in that answers each request with what `answer` gives for its path.
fn answering(
    answer: impl Fn(&str) -> (&'static str, String) + Send + 'static,
) -> (Server, tempfile::TempDir) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/group/app", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut c in listener.incoming().flatten() {
            let mut lines = BufReader::new(c.try_clone().unwrap()).lines();
            let first = lines.next().and_then(Result::ok).unwrap_or_default();
            while lines
                .next()
                .and_then(Result::ok)
                .is_some_and(|l| !l.is_empty())
            {}
            let (status, body) = answer(first.split(' ').nth(1).unwrap_or_default());
            let _ = write!(
                c,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "test").unwrap();
    let server = Server::new(&url, token.to_str().unwrap(), None).unwrap();
    (server, dir)
}

#[tokio::test]
async fn a_commit_with_a_page_full_of_builds_loses_its_own_checks_and_not_the_list() {
    let (server, _dir) = answering(|at| {
        let body = if at.contains("/statuses?") {
            let many = if at.contains("aaaa") { PAGE } else { 1 };
            let job = json!({"name": "a", "status": "success"});
            serde_json::Value::from(vec![job; many])
        } else {
            let mr = |iid: u64, sha: &str| json!({"iid": iid, "sha": sha, "source_project_id": 1, "target_project_id": 1});
            json!([mr(1, "aaaa"), mr(2, "bbbb")])
        };
        ("200 OK", body.to_string())
    });
    let prs = server.open_prs(false).await.unwrap();
    assert!(prs[0].checks.is_none());
    assert_eq!(prs[1].checks.as_ref().map(Vec::len), Some(1));
}

#[tokio::test]
async fn only_a_refusal_of_a_right_speaks_of_the_tokens_scope() {
    for (status, named) in [
        ("403 Forbidden", true),
        ("404 Not Found", true),
        ("500 Internal", false),
        ("502 Bad Gateway", false),
    ] {
        let (server, _dir) = answering(move |_| (status, "{}".into()));
        let err = server.check().await.unwrap_err().to_string();
        assert_eq!(err.contains("the token needs"), named, "{err}");
    }
}
