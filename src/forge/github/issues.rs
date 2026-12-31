//! What the end of a task asks of its issue (#3172): the open pull requests that name it, and
//! its close.

use std::collections::BTreeSet;

use anyhow::Result;
use serde_json::Value;

use super::{orphans::json, text};

/// The open PRs of `repo` that name its issue `n`: in the title, among what they close, or after
/// a word such as `Refs` in the body. A number the body only mentions names nothing.
pub async fn open_prs_naming(bin: &str, repo: &str, n: u64) -> Result<Vec<u64>> {
    let args = [
        "pr",
        "list",
        "-R",
        repo,
        "--state",
        "open",
        "--limit",
        "200",
        "--json",
        "number,title,body,closingIssuesReferences",
    ];
    let prs = json(bin, &args).await?;
    let all = prs.as_array().into_iter().flatten();
    Ok(all
        .filter(|pr| names(pr, repo, n))
        .filter_map(|pr| pr["number"].as_u64())
        .collect())
}

/// Closes the issue `n` of `repo`: as done, or with `planned` false as not planned.
pub async fn close_issue(bin: &str, repo: &str, n: u64, planned: bool) -> Result<()> {
    let path = format!("repos/{repo}/issues/{n}");
    let why = match planned {
        true => "state_reason=completed",
        false => "state_reason=not_planned",
    };
    let args = [
        "api",
        "-X",
        "PATCH",
        &path,
        "-f",
        "state=closed",
        "-f",
        why,
        "--silent",
    ];
    text(bin, &args).await.map(drop)
}

fn names(pr: &Value, repo: &str, n: u64) -> bool {
    let closes = pr["closingIssuesReferences"].as_array();
    let closes = closes.into_iter().flatten().any(|i| {
        let r = &i["repository"];
        let at = (r["owner"]["login"].as_str()).zip(r["name"].as_str());
        i["number"].as_u64() == Some(n)
            && at.is_none_or(|(o, r)| format!("{o}/{r}").eq_ignore_ascii_case(repo))
    });
    closes || named(pr, repo).contains(&n)
}

/// The issues of `repo` that the text of a pull request names: any in its title, and in its body
/// those after a word such as `Refs`.
pub fn named(pr: &Value, repo: &str) -> BTreeSet<u64> {
    let said = |field: &str| pr[field].as_str().unwrap_or("");
    let mut all = refs(said("title"), repo, false);
    all.extend(refs(said("body"), repo, true));
    all
}

/// The numbers `#n` of `repo` in `text`; with `led`, only in a list that a word such as `Refs`,
/// `Closes` or `Part of` begins.
fn refs(text: &str, repo: &str, led: bool) -> BTreeSet<u64> {
    let mut all = BTreeSet::new();
    for line in text.lines() {
        let (mut in_list, mut after_part) = (false, false);
        let words = line.split(|c: char| c.is_whitespace() || "(),;[]".contains(c));
        for w in words.filter(|w| !w.is_empty()) {
            let bare = w.trim_end_matches(['.', ':', '*']).trim_start_matches('*');
            let Some((at, digits)) = bare.split_once('#') else {
                let word = bare.to_ascii_lowercase();
                let leads = [
                    "ref", "refs", "close", "closes", "closed", "fix", "fixes", "fixed", "resolve",
                    "resolves", "resolved",
                ];
                // "the half of #7" names nothing, "part of #7" does.
                in_list = leads.contains(&word.as_str())
                    || after_part && word == "of"
                    || in_list && word == "and";
                after_part = word == "part";
                continue;
            };
            let here = at.is_empty() || at.eq_ignore_ascii_case(repo);
            if here && (in_list || !led) {
                all.extend(digits.parse::<u64>());
            }
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pull_request_names_an_issue_by_title_close_or_a_word_before_it() {
        let named = |title: &str, body: &str| {
            let pr = serde_json::json!({"number": 1, "title": title, "body": body});
            names(&pr, "o/r", 7)
        };
        for title in ["x (Refs #7)", "x (Fixes #5, #7)", "#7: x", "x o/r#7"] {
            assert!(named(title, ""), "{title}");
        }
        for title in ["x (#70)", "x a/b#7", "x 7"] {
            assert!(!named(title, ""), "{title}");
        }
        for body in [
            "a\nRefs #7.",
            "Closes #5, #7",
            "Part of o/r#7",
            "**Fixes** #5 and #7",
        ] {
            assert!(named("x", body), "{body}");
        }
        for body in [
            "as #7 did",
            "see #7",
            "the case of #7",
            "the second half of #7",
            "Refs #5\n#7 is another",
        ] {
            assert!(!named("x", body), "{body}");
        }
        let at = |name: &str| {
            let i = serde_json::json!({"number": 7,
                "repository": {"name": name, "owner": {"login": "o"}}});
            names(
                &serde_json::json!({"closingIssuesReferences": [i]}),
                "o/r",
                7,
            )
        };
        assert!(at("r") && !at("other"));
    }

    /// The end of a task and the ring about free work (#2576) ask the same rule.
    #[test]
    fn a_text_names_all_the_issues_of_its_lists() {
        let of = |title: &str, body: &str| {
            let pr = serde_json::json!({"title": title, "body": body});
            named(&pr, "o/r")
        };
        assert_eq!(of("x", "Closes #1, #2 and #3. After #4"), [1, 2, 3].into());
        assert_eq!(of("x (#5)", "Refs o/r#6, a/b#7\nsee #8"), [5, 6].into());
    }
}
