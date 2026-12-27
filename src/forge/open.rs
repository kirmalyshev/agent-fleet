//! Pull requests and their checks, as every forge's answer is read into.

use serde::Deserialize;

/// An open PR. The names it is read by are those of `gh pr list --json`.
#[derive(Debug, Deserialize)]
pub struct OpenPr {
    pub number: u64,
    pub title: String,
    #[serde(rename = "headRefName")]
    pub branch: String,
    #[serde(rename = "isDraft")]
    pub draft: bool,
    pub url: String,
    /// `MERGEABLE`, `CONFLICTING` or `UNKNOWN`.
    #[serde(default)]
    pub mergeable: String,
    #[serde(rename = "statusCheckRollup", default)]
    pub checks: Option<Vec<Check>>,
    /// The head commit; only the coordinator tick asks for it.
    #[serde(rename = "headRefOid", default)]
    pub head: String,
    /// `APPROVED`, `CHANGES_REQUESTED`, `REVIEW_REQUIRED` or empty; only the tick asks for it.
    #[serde(rename = "reviewDecision", default)]
    pub review: String,
    /// The branch it merges into; only the tick asks for it.
    #[serde(rename = "baseRefName", default)]
    pub base: String,
}

/// A PR by its head, as `gh pr list --json headRefName,state,headRefOid,number` gives it.
#[derive(Debug, Clone, Deserialize)]
pub struct Pr {
    #[serde(rename = "headRefName")]
    pub branch: String,
    /// `OPEN`, `MERGED` or `CLOSED`.
    pub state: String,
    #[serde(rename = "headRefOid")]
    pub tip: String,
    pub number: u64,
}

/// A check run (`status`, `conclusion`) or a commit status (`state`).
#[derive(Debug, Default, Deserialize)]
pub struct Check {
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub conclusion: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    /// A check run's name; a commit status has a `context` instead.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub context: Option<String>,
    #[serde(rename = "startedAt", default)]
    pub started: Option<String>,
    #[serde(rename = "completedAt", default)]
    pub completed: Option<String>,
}

impl Check {
    pub fn failed(&self) -> bool {
        matches!(
            self.conclusion.as_deref(),
            Some("FAILURE" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE")
        ) || matches!(self.state.as_deref(), Some("FAILURE" | "ERROR"))
    }
}

/// What `open` found or left on the server.
#[derive(Debug, PartialEq)]
pub struct Opened {
    pub url: String,
    pub number: u64,
    /// The branch it goes into.
    pub target: String,
    /// It was open before this call.
    pub existed: bool,
}

/// What a merge reads of a pull request on a server of the settings.
pub(crate) struct Landing {
    /// `OPEN`, `MERGED` or `CLOSED`.
    pub state: &'static str,
    pub head: String,
    /// The branch it goes into, and the server's number of that branch's project.
    pub base: String,
    pub project: u64,
    /// The branch it comes from, with its project's number.
    pub source: Option<(u64, String)>,
    /// The merge strategy chosen for it, in the server's words.
    pub strategy: String,
    /// Why the fleet does not merge it at all, however its builds end.
    pub refused: Option<String>,
}
