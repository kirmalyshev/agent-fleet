//! Which card asks the operator's yes to a merge, and to what (#2898). One rule for the merge
//! that looks for the yes (`merge/mode.rs`) and for the Inbox that offers it.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Ask, State};

/// The `--rule` of the only card that says yes to a merge.
pub const MERGE_APPROVAL: &str = "merge approval";

/// Whether `rule` is [`MERGE_APPROVAL`], in any case.
pub fn is_merge_approval(rule: Option<&str>) -> bool {
    rule.is_some_and(|r| r.trim().eq_ignore_ascii_case(MERGE_APPROVAL))
}

/// The merge a yes to a card approves.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MergeAsked {
    pub repo: String,
    pub pr: u64,
    /// The full head, 40 hex: the yes is of this one.
    pub head: String,
}

/// The full heads `text` names, each once: its 40-hex words.
fn heads_named(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() == 40 && w.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
        .collect()
}

impl State {
    /// The `owner/repo` and number of a reference to one pull request.
    fn owned_pr<'a>(&self, reference: Option<&'a str>) -> Option<(&'a str, u64)> {
        self.referred_pr(reference?).filter(|(slug, _)| {
            (slug.split_once('/'))
                .is_some_and(|(owner, repo)| !owner.is_empty() && !repo.is_empty())
        })
    }

    /// The pull request whose merge `ask` puts to the operator, also where a yes to it would
    /// approve none ([`Self::merge_asked`]): under `visible` such a card still holds the merge.
    pub(crate) fn merge_card_pr<'a>(&self, ask: &'a Ask) -> Option<(&'a str, u64)> {
        (ask.addressee.is_none() && is_merge_approval(ask.rule.as_deref()))
            .then(|| self.owned_pr(ask.reference.as_deref()))
            .flatten()
    }

    /// The merge an approval of `ask` is a yes to; `None`: an answer to it approves no merge.
    pub(crate) fn merge_asked(&self, ask: &Ask) -> Option<MergeAsked> {
        self.merge_card_pr(ask)?;
        self.merge_named(ask.reference.as_deref(), &ask.question)
            .ok()
    }

    /// The one merge that a merge card's reference and question name together, or why they name
    /// none: the person reads the question, the merge looks for the reference.
    pub(crate) fn merge_named(
        &self,
        reference: Option<&str>,
        question: &str,
    ) -> Result<MergeAsked, &'static str> {
        let Some((repo, pr)) = self.owned_pr(reference) else {
            return Err("--ref names no pull request as owner/repo#n");
        };
        if let Some((asked, n)) = self.pr_in("", question)
            && (n != pr || !asked.eq_ignore_ascii_case(repo))
        {
            return Err("the question names another pull request than --ref");
        }
        let mut heads = heads_named(question).into_iter();
        match (heads.next(), heads.next()) {
            (Some(head), None) => Ok(MergeAsked {
                repo: repo.into(),
                pr,
                head,
            }),
            (None, _) => Err("the question names no full head (40 hex digits)"),
            (Some(_), Some(_)) => Err("the question names more than one full head"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_merge_is_named_by_one_pull_request_and_one_full_head() {
        let (head, other) = ("0123456789".repeat(4), "abcdef0123".repeat(4));
        let s = State::default();
        let why = |reference: &str, question: String| {
            s.merge_named(Some(reference), &question).map(|m| m.head)
        };
        assert_eq!(
            why("o/r#7", format!("Merge O/R#7 at {head}.")),
            Ok(head.clone())
        );
        assert_eq!(
            why("o/r#7", format!("{head}, yes {head}?")),
            Ok(head.clone())
        );
        for reference in ["r#7", "#7", "/r#7", "o/#7", "o/r"] {
            let said = why(reference, format!("Merge at {head}?")).unwrap_err();
            assert!(said.contains("owner/repo#n"), "{reference}: {said}");
        }
        let said = why("o/r#7", format!("Merge o/r#9 at {head}?")).unwrap_err();
        assert!(said.contains("another pull request"), "{said}");
        let said = why("o/r#7", "Merge o/r#7 at 0123456?".into()).unwrap_err();
        assert!(said.contains("no full head"), "{said}");
        let said = why("o/r#7", format!("Merge {head} or {other}?")).unwrap_err();
        assert!(said.contains("more than one"), "{said}");
    }
}
