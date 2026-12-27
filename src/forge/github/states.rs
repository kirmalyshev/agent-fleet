//! Where the issues and pull requests of a repository stand, asked of `gh` in one query.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};

use super::command;
use crate::event::RecordState;
use crate::forge::Told;
use std::time::Duration as Wait;

/// `gh api graphql` asking after all of `recs` at once: `r<i>` aliases keep the caller's
/// indexing. `issueOrPullRequest` covers a task's number either way the record was made —
/// a union takes no field directly, so `state` aliases per fragment and `verdict` reads
/// whichever came back.
fn records_query(recs: &[u64]) -> String {
    let mut q =
        String::from("query($owner:String!,$name:String!){repository(owner:$owner,name:$name){");
    for (i, n) in recs.iter().enumerate() {
        q.push_str(&format!(
            "r{i}:issueOrPullRequest(number:{n}){{... on Issue{{issueState:state stateReason closedAt}} ... on PullRequest{{prState:state closedAt}}}}"
        ));
    }
    q.push_str("}}");
    q
}

/// What `node` says of its record: a merged pull request or an issue closed as completed is
/// completed, any other close is not planned. A missing or errored node, or a state not known
/// here, says nothing.
fn verdict(node: &serde_json::Value) -> Option<Told> {
    let state = node["issueState"]
        .as_str()
        .or_else(|| node["prState"].as_str())?;
    let state = match state {
        "OPEN" => RecordState::Open,
        "MERGED" => RecordState::Completed,
        "CLOSED" if node["stateReason"].as_str() == Some("COMPLETED") => RecordState::Completed,
        "CLOSED" => RecordState::NotPlanned,
        _ => return None,
    };
    let at = node["closedAt"].as_str().and_then(|at| at.parse().ok());
    Some(Told { state, at })
}

/// Where `repo`'s records stand, asked of `gh` (`AGENT_FLEET_GH` names it) in batches.
/// An unknown one is not in the answer and leaves its task alone. One alias's error answers for that record alone; an answer with no
/// `data.repository` at all is a failed read, never "everything open".
/// `-f` keeps `owner`/`name` strings: a numeric name must not become an Int variable.
pub(in crate::forge) async fn record_states(
    gh: &str,
    repo: &str,
    recs: &[u64],
) -> Result<BTreeMap<u64, Told>> {
    let (o, n) = repo.split_once('/').context("repo is owner/name")?;
    let mut out = BTreeMap::new();
    for chunk in recs.chunks(crate::forge::RECORDS_A_QUERY) {
        let owner = format!("owner={o}");
        let name = format!("name={n}");
        let query = format!("query={}", records_query(chunk));
        let args = ["api", "graphql", "-f", &owner, "-f", &name, "-f", &query];
        let c = tokio::process::Command::from(command(gh, &args)?);
        let got = crate::kill::limited(c, Wait::from_secs(30))
            .await
            .with_context(|| format!("gh api graphql for {repo}"))?;
        // `gh` prints the response — partial `errors` and all — even when it then exits
        // nonzero. A record that errored answers null and is left alone; an answer that
        // holds no `data.repository` at all — a bad query, a dead token — fails the batch.
        let v: serde_json::Value = serde_json::from_slice(&got.stdout).with_context(|| {
            format!(
                "gh api graphql for {repo}: {}",
                String::from_utf8_lossy(&got.stderr).trim()
            )
        })?;
        if v["data"]["repository"].is_null() {
            let why = v["errors"]
                .as_array()
                .map(|es| {
                    es.iter()
                        .filter_map(|e| e["message"].as_str())
                        .collect::<Vec<_>>()
                        .join("; ")
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| String::from_utf8_lossy(&got.stderr).trim().to_string());
            bail!("gh api graphql for {repo}: {why}");
        }
        for (i, n) in chunk.iter().enumerate() {
            if let Some(s) = verdict(&v["data"]["repository"][format!("r{i}")]) {
                out.insert(*n, s);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_records_query_asks_every_record_of_one_repository() {
        let q = records_query(&[3, 7, 8]);
        assert_eq!(
            q,
            "query($owner:String!,$name:String!){repository(owner:$owner,name:$name){\
             r0:issueOrPullRequest(number:3){... on Issue{issueState:state stateReason closedAt} ... on PullRequest{prState:state closedAt}}\
             r1:issueOrPullRequest(number:7){... on Issue{issueState:state stateReason closedAt} ... on PullRequest{prState:state closedAt}}\
             r2:issueOrPullRequest(number:8){... on Issue{issueState:state stateReason closedAt} ... on PullRequest{prState:state closedAt}}}}"
        );
    }

    #[test]
    fn a_record_is_completed_when_it_says_done_and_not_planned_else() {
        let v = |s: &str| verdict(&serde_json::from_str(s).unwrap()).map(|t| (t.state, t.at));
        let at: chrono::DateTime<chrono::Utc> = "2026-03-02T10:00:00Z".parse().unwrap();
        assert_eq!(
            v(
                r#"{"issueState":"CLOSED","stateReason":"COMPLETED","closedAt":"2026-03-02T10:00:00Z"}"#
            ),
            Some((RecordState::Completed, Some(at)))
        );
        for reason in ["\"NOT_PLANNED\"", "\"DUPLICATE\"", "\"REOPENED\"", "null"] {
            let node = format!(r#"{{"issueState":"CLOSED","stateReason":{reason}}}"#);
            assert_eq!(v(&node), Some((RecordState::NotPlanned, None)), "{reason}");
        }
        assert_eq!(
            v(r#"{"issueState":"OPEN","stateReason":null,"closedAt":null}"#),
            Some((RecordState::Open, None))
        );
        assert_eq!(
            v(r#"{"prState":"MERGED"}"#),
            Some((RecordState::Completed, None))
        );
        assert_eq!(
            v(r#"{"prState":"CLOSED"}"#),
            Some((RecordState::NotPlanned, None))
        );
        assert_eq!(
            v(r#"{"prState":"MERGED","closedAt":"yesterday"}"#),
            Some((RecordState::Completed, None)),
            "a date that cannot be read is no date"
        );
        assert_eq!(v(r#"{"prState":"SOMETHING_NEW"}"#), None);
        assert_eq!(v("null"), None, "a record GitHub does not know");
    }

    #[tokio::test]
    async fn one_bad_record_fails_only_itself() {
        // `gh` exits nonzero over a per-field `errors` list yet still prints the data that
        // answered: the good alias's verdict lands, the bad one is left alone (#785).
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        crate::write_script(
            &gh,
            concat!(
                "#!/bin/sh\nprintf '%s ' \"$@\" > \"$0.args\"\nprintf '%s' '{\"data\":{\"repository\":{",
                "\"r0\":{\"issueState\":\"CLOSED\",\"stateReason\":\"COMPLETED\"},",
                "\"r1\":null}},",
                "\"errors\":[{\"message\":\"Could not resolve\"}]}'\nexit 1\n"
            ),
        );
        let got = record_states(gh.to_str().unwrap(), "o/p", &[1, 2])
            .await
            .unwrap();
        assert_eq!(got[&1].state, RecordState::Completed);
        assert_eq!(got.get(&2), None);
        // `-f` keeps owner/name strings: a numeric repo name must stay a String variable.
        let args = std::fs::read_to_string(dir.path().join("gh.args")).unwrap();
        assert!(args.contains("-f owner=o"), "{args}");
        assert!(args.contains("-f name=p"), "{args}");
        assert!(!args.contains("-F "), "{args}");
        let bad = dir.path().join("gh-bad");
        crate::write_script(&bad, "#!/bin/sh\necho 'boom' >&2\nexit 1\n");
        assert!(
            record_states(bad.to_str().unwrap(), "o/p", &[1])
                .await
                .is_err()
        );
        // A response that holds no `data.repository` — a bad query, a dead token — is a
        // failed read, never "everything open".
        let erronly = dir.path().join("gh-erronly");
        crate::write_script(
            &erronly,
            concat!(
                "#!/bin/sh\nprintf '%s' '{\"errors\":[{\"message\":",
                "\"Cannot make selections on issueOrPullRequest\"}]}'\nexit 1\n"
            ),
        );
        let err = record_states(erronly.to_str().unwrap(), "o/p", &[1])
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("issueOrPullRequest"),
            "the GraphQL error surfaces: {err:#}"
        );
    }
}
