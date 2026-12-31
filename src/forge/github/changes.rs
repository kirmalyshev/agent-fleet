//! What changed among the issues and pull requests of a repository, asked so that an unchanged
//! answer costs nothing (#2576): with the mark (`ETag`) of the last answer.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::forge::Changes;

/// As many as GitHub gives in one answer.
pub(in crate::forge) const PAGE: usize = 100;

/// Page `page` of what of `repo` was touched since `since`, open and closed; of all that is open
/// with no `since`.
pub(in crate::forge) async fn changed(
    bin: &str,
    repo: &str,
    since: Option<DateTime<Utc>>,
    page: usize,
    mark: Option<&str>,
) -> Result<Changes> {
    let mut url = format!("repos/{repo}/issues?per_page={PAGE}&page={page}&sort=updated");
    match since {
        Some(at) => url += &format!("&state=all&since={}", at.format("%Y-%m-%dT%H:%M:%SZ")),
        None => url += "&state=open",
    }
    let mark = mark.map(|m| format!("If-None-Match: {m}"));
    let mut args = vec!["api", "-i"];
    if let Some(mark) = &mark {
        args.extend(["-H", mark]);
    }
    args.push(&url);
    // `gh` exits 1 for a 304 too: the first line says what came.
    let out = super::output(bin, &args, super::LIMIT).await?;
    read(&String::from_utf8_lossy(&out.stdout)).with_context(|| {
        let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
        format!("gh api issues of {repo}: {said}")
    })
}

fn read(answer: &str) -> Result<Changes> {
    let answer = answer.replace("\r\n", "\n");
    let (head, body) = answer.split_once("\n\n").unwrap_or((&answer, ""));
    let mut lines = head.lines();
    let status: u16 = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1)?.parse().ok())
        .context("no answer")?;
    let headers: Vec<(String, &str)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.to_lowercase(), v.trim()))
        .collect();
    let header = |name: &str| headers.iter().find(|(k, _)| k == name).map(|(_, v)| *v);
    let number = |name: &str| header(name).and_then(|v| v.parse::<i64>().ok());
    let items = match status {
        200 => Some(serde_json::from_str::<Vec<Value>>(body).context("bad JSON")?),
        _ => None,
    };
    Ok(Changes {
        status,
        items,
        mark: header("etag").map(str::to_string),
        left: number("x-ratelimit-remaining"),
        again: number("x-ratelimit-reset").and_then(|s| DateTime::from_timestamp(s, 0)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_read_with_its_mark_and_what_is_left() {
        let ok = "HTTP/2.0 200 OK\r\nEtag: W/\"ab\"\r\nX-Ratelimit-Remaining: 499\r\n\
                  X-Ratelimit-Reset: 1798708424\r\n\r\n[{\"number\": 1}]\n";
        let c = read(ok).unwrap();
        assert_eq!((c.status, c.left), (200, Some(499)));
        assert_eq!(c.mark.as_deref(), Some("W/\"ab\""));
        assert_eq!(c.again.unwrap().timestamp(), 1_798_708_424);
        assert_eq!(c.items.unwrap().len(), 1);
        let same = read("HTTP/2.0 304 Not Modified\r\nEtag: \"ab\"\r\n\r\n").unwrap();
        assert_eq!((same.status, same.items), (304, None));
        let gone = read("HTTP/2.0 404 Not Found\n\n{\"message\": \"Not Found\"}").unwrap();
        assert_eq!((gone.status, gone.items), (404, None));
        assert!(read("").is_err(), "no answer is never an empty list");
        assert!(read("HTTP/2.0 200 OK\n\n<html>").is_err());
    }
}
