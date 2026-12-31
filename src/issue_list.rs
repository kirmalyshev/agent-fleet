//! The open issues of the repositories the fleet works in, as the forge last said them (#2576).
//! `issues.json` in the data dir of the host that rings about agents at rest. What could not be
//! read is said as not read, never as no work.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::event::ForgeTitle;
use crate::forge::Changes;

/// How often a repository is asked. An unchanged answer costs no call of the hour's.
const EVERY: Duration = Duration::minutes(5);
/// With fewer calls left than this the rest of the hour is for others.
const LEAVE: i64 = 500;
/// Pages of a first read: 2,000 open issues and pull requests.
const PAGES: usize = 20;
/// How long the end of a pull request is kept.
const ENDED_KEPT: Duration = Duration::days(30);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Issue {
    /// A stranger's words: cleaned and cut when read, and in no ring.
    pub title: ForgeTitle,
    pub created: DateTime<Utc>,
    pub touched: DateTime<Utc>,
    #[serde(default)]
    pub assigned: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Repo {
    /// Everything touched up to here is in.
    #[serde(default)]
    since: Option<DateTime<Utc>>,
    /// The forge's mark of its last answer to a question from `since`.
    #[serde(default)]
    mark: Option<String>,
    #[serde(default)]
    asked: Option<DateTime<Utc>>,
    /// When it last answered.
    #[serde(default)]
    pub read: Option<DateTime<Utc>>,
    /// Why the last question got no answer.
    #[serde(default)]
    pub refused: Option<String>,
    #[serde(default)]
    pub open: BTreeMap<u64, Issue>,
    /// By open pull request: the issues it says it is about.
    #[serde(default)]
    pulls: BTreeMap<u64, BTreeSet<u64>>,
    /// The pull requests that ended since `noted`, for `ENDED_KEPT`.
    #[serde(default)]
    ended: BTreeMap<u64, EndedPull>,
    /// Since when each end of a pull request is noted: what ended before is not known.
    #[serde(default)]
    pub noted: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EndedPull {
    about: BTreeSet<u64>,
    pub at: DateTime<Utc>,
    pub merged: bool,
}

impl Repo {
    /// Whether an open pull request is about issue `n`.
    pub fn has_pull(&self, n: u64) -> bool {
        self.pulls.values().any(|about| about.contains(&n))
    }

    /// Whether the pull request `n` is open.
    pub fn is_open_pull(&self, n: u64) -> bool {
        self.pulls.contains_key(&n)
    }

    /// The pull requests about issue `n` that ended.
    pub fn ended(&self, n: u64) -> impl Iterator<Item = &EndedPull> {
        self.ended.values().filter(move |p| p.about.contains(&n))
    }

    /// Whether it was read a moment ago, so that what is not in it is not there.
    pub fn is_fresh(&self, now: DateTime<Utc>) -> bool {
        self.refused.is_none() && self.read.is_some_and(|at| now - at < EVERY * 3)
    }

    fn take(&mut self, name: &str, items: &[Value]) {
        for v in items {
            let Some(n) = v["number"].as_u64() else {
                continue;
            };
            self.open.remove(&n);
            self.pulls.remove(&n);
            self.ended.remove(&n);
            let text = |k: &str| v[k].as_str().unwrap_or_default();
            if v["state"].as_str() != Some("open") {
                if let (Some(pull), Ok(at)) = (v.get("pull_request"), text("closed_at").parse()) {
                    let about = crate::forge::issues_named(v, name);
                    let merged = pull["merged_at"].is_string();
                    self.ended.insert(n, EndedPull { about, at, merged });
                }
                continue;
            }
            if v.get("pull_request").is_some() {
                self.pulls.insert(n, crate::forge::issues_named(v, name));
            } else if let (Ok(created), Ok(touched)) =
                (text("created_at").parse(), text("updated_at").parse())
            {
                let assigned = v["assignees"].as_array().is_some_and(|a| !a.is_empty());
                let title = text("title").to_string().into();
                let issue = Issue {
                    title,
                    created,
                    touched,
                    assigned,
                };
                self.open.insert(n, issue);
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct List {
    /// By `owner/name`.
    #[serde(default)]
    pub repos: BTreeMap<String, Repo>,
    /// The hour's calls are nearly used: nobody is asked before.
    #[serde(default)]
    wait: Option<DateTime<Utc>>,
}

pub fn file(data_dir: &Path) -> PathBuf {
    data_dir.join("issues.json")
}

impl List {
    /// Reads anew what of `repos` was not asked for `EVERY`, all of them when `now_all`. A
    /// repository that is no longer among them is forgotten.
    pub async fn refresh(&mut self, gh: &str, repos: &BTreeSet<String>, all: bool) {
        self.repos.retain(|r, _| repos.contains(r));
        for name in repos {
            let now = Utc::now();
            if self.wait.is_some_and(|w| now < w) {
                let r = self.repos.entry(name.clone()).or_default();
                r.refused = Some("few calls to the forge are left this hour".into());
                continue;
            }
            let r = self.repos.entry(name.clone()).or_default();
            if !all && r.asked.is_some_and(|at| now - at < EVERY) {
                continue;
            }
            r.asked = Some(now);
            if let Some(wait) = read(gh, name, r, now).await {
                self.wait = Some(wait);
            }
        }
    }

    /// Only what was answered at `at` or later: what a ring may name.
    pub fn answered_since(&self, at: DateTime<Utc>) -> List {
        let mut fresh = self.clone();
        let answered = |r: &Repo| r.refused.is_none() && r.read.is_some_and(|read| read >= at);
        fresh.repos.retain(|_, r| answered(r));
        fresh
    }

    /// `doctor`'s words on what could not be read.
    pub fn unread(&self) -> impl Iterator<Item = (&str, String)> {
        self.repos.iter().filter_map(|(name, r)| {
            let why = r.refused.as_ref()?;
            let since = r.read.map_or("never read".to_string(), |at| {
                format!("not read since {}", at.format("%-d %b %H:%MZ"))
            });
            Some((name.as_str(), format!("its open issues are {since}: {why}")))
        })
    }
}

/// One repository; answers until when nobody asks, when few calls are left.
async fn read(gh: &str, name: &str, r: &mut Repo, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let mut fresh = r.clone();
    let mut wait = None;
    for page in 1..=PAGES {
        let mark = r.mark.as_deref().filter(|_| page == 1);
        let c = match crate::forge::changed(gh, name, r.since, page, mark).await {
            Ok(c) => c,
            Err(err) => {
                r.refused = Some(format!("{err:#}"));
                return wait;
            }
        };
        let Changes { status, items, .. } = &c;
        if c.left.is_some_and(|n| n < LEAVE) {
            wait = c.again;
        }
        match (status, items) {
            (304, _) => break,
            (_, Some(items)) => {
                fresh.take(name, items);
                let touched = items.iter().filter_map(|v| v["updated_at"].as_str());
                let newest = touched.filter_map(|t| t.parse().ok()).max();
                fresh.since = fresh.since.max(newest);
                if page == 1 {
                    fresh.mark = c.mark.clone();
                }
                if items.len() < crate::forge::CHANGES_A_PAGE {
                    break;
                }
            }
            (status, None) => {
                r.refused = Some(format!("the forge answers {status}"));
                return wait;
            }
        }
    }
    // The mark answers the question it came with; one from another moment has none yet.
    if fresh.since != r.since {
        fresh.mark = None;
    }
    fresh.read = Some(now);
    // A first read lists what is open alone, so ends are known from here on.
    fresh.noted = fresh.noted.or(Some(now));
    fresh.ended.retain(|_, p| now - p.at < ENDED_KEPT);
    fresh.refused = None;
    *r = fresh;
    wait
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(n: u64, state: &str, pull: Option<&str>) -> Value {
        let mut v = json!({"number": n, "state": state, "title": format!("t{n}"), "assignees": [],
            "created_at": "2026-12-30T10:00:00Z", "updated_at": "2026-12-31T06:00:00Z"});
        if let Some(body) = pull {
            v["pull_request"] = json!({});
            v["body"] = json!(body);
        }
        v
    }

    #[test]
    fn what_closes_leaves_the_list() {
        let mut r = Repo::default();
        r.take(
            "o/r",
            &[
                item(1, "open", None),
                item(2, "open", None),
                item(3, "open", Some("Refs #2")),
            ],
        );
        assert_eq!(r.open.keys().copied().collect::<Vec<_>>(), [1, 2]);
        assert!(r.has_pull(2) && !r.has_pull(1));
        r.take(
            "o/r",
            &[item(1, "closed", None), item(3, "closed", Some("Refs #2"))],
        );
        assert_eq!(r.open.keys().copied().collect::<Vec<_>>(), [2]);
        assert!(!r.has_pull(2));
        // How a pull request ended, until it is opened again.
        let ended = |r: &Repo| r.ended(2).map(|p| p.merged).collect::<Vec<_>>();
        let mut over = item(3, "closed", Some("Refs #2"));
        over["closed_at"] = json!("2026-12-31T07:00:00Z");
        for (merged_at, merged) in [(json!(null), false), (json!("2026-12-31T07:00:00Z"), true)] {
            over["pull_request"] = json!({ "merged_at": merged_at });
            r.take("o/r", &[over.clone()]);
            assert_eq!(ended(&r), [merged]);
            assert_eq!(r.ended(1).count(), 0);
        }
        r.take("o/r", &[item(3, "open", Some("Refs #2"))]);
        assert!(ended(&r).is_empty() && r.is_open_pull(3));
    }

    /// 403, 404 and no answer: what was known stays, and it is said as not read.
    #[tokio::test]
    async fn a_repository_that_does_not_answer_is_not_read_and_the_others_are() {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        crate::write_script(
            &gh,
            "#!/bin/sh\ncase \"$*\" in\n*o/gone*) printf 'HTTP/2.0 404 Not Found\\n\\n{}'; exit 1;;\n\
             *o/shut*) printf 'HTTP/2.0 403 Forbidden\\n\\n{}'; exit 1;;\n\
             *o/dead*) echo 'no network' >&2; exit 1;;\n\
             *) printf 'HTTP/2.0 200 OK\\nEtag: \"a\"\\n\\n[{\"number\":7,\"state\":\"open\",\"title\":\"t\",\"assignees\":[],\"created_at\":\"2026-12-30T10:00:00Z\",\"updated_at\":\"2026-12-31T06:00:00Z\"}]';;\nesac\n",
        );
        let mut l = List::default();
        let repos = BTreeSet::from(["o/dead", "o/gone", "o/r", "o/shut"].map(String::from));
        l.refresh(gh.to_str().unwrap(), &repos, false).await;
        assert!(l.repos["o/r"].open.contains_key(&7));
        let said: Vec<_> = l.unread().collect();
        let names: Vec<_> = said.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["o/dead", "o/gone", "o/shut"], "{said:?}");
        for (of, why) in said
            .iter()
            .zip(["", "the forge answers 404", "the forge answers 403"])
        {
            let start = format!("its open issues are never read: {why}");
            assert!(of.1.starts_with(&start), "{of:?}");
        }
    }
}
