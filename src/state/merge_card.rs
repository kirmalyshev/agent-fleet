//! Which card asks the operator's yes to a merge, and to what (#2898). One rule for the merge
//! that looks for the yes (`merge/mode.rs`) and for the Inbox that offers it.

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

/// The first 40-hex word of `text`.
pub fn head_named(text: &str) -> Option<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .find(|w| w.len() == 40 && w.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
}

impl State {
    /// The pull request whose merge `ask` puts to the operator, also where it names no head.
    pub(crate) fn merge_card_pr<'a>(&self, ask: &'a Ask) -> Option<(&'a str, u64)> {
        if ask.addressee.is_some() || !is_merge_approval(ask.rule.as_deref()) {
            return None;
        }
        let pr = self.referred_pr(ask.reference.as_deref()?)?;
        (!pr.0.is_empty()).then_some(pr)
    }

    /// The merge an approval of `ask` is a yes to; `None`: an answer to it approves no merge.
    pub(crate) fn merge_asked(&self, ask: &Ask) -> Option<MergeAsked> {
        let (repo, pr) = self.merge_card_pr(ask)?;
        Some(MergeAsked {
            repo: repo.into(),
            pr,
            head: head_named(&ask.question)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_full_head_names_a_head() {
        const HEAD: &str = "0123456789012345678901234567890123456789";
        assert_eq!(head_named("Merge o/r#7 at 0123456?"), None);
        assert_eq!(head_named(&format!("at {HEAD}.")).as_deref(), Some(HEAD));
    }
}
