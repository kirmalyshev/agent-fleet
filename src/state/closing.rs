//! The closing words of a lead (#3004): a `DONE`, `MERGED` or `INFO` from above asks for no answer,
//! so once read it holds no agent whose every task has ended. What came before it still does.

use super::*;

/// The closing words an agent was told last, with no other tell after them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ClosingWords {
    /// The newest of them. One that is not `State::told` is of an older state: it says nothing.
    pub at: DateTime<Utc>,
    /// The last tell before them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<DateTime<Utc>>,
    /// Those not read. One that expires unread stays.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unread: BTreeSet<String>,
}

impl State {
    /// Notes the tell `id` to `to` beside `told`, before `told` takes its time.
    pub(super) fn note_closing(
        &mut self,
        id: &str,
        from: &str,
        to: &str,
        kind: &str,
        ts: DateTime<Utc>,
    ) {
        use crate::event::TellKind::{self, Done, Info, Merged};
        let last = self.told.get(to).copied();
        let open = self.closing.remove(to).filter(|c| Some(c.at) == last);
        if !matches!(TellKind::parse(kind), Done | Merged | Info) || !self.above(from, to) {
            return;
        }
        let mut closing = open.unwrap_or(ClosingWords {
            at: ts,
            before: last,
            unread: BTreeSet::new(),
        });
        closing.at = ts;
        closing.unread.insert(id.into());
        self.closing.insert(to.into(), closing);
    }

    /// The tell `id` moved: read, it is no closing word that still waits.
    pub(super) fn closing_follow(&mut self, id: &str) {
        if self
            .mail
            .get(id)
            .is_some_and(|m| matches!(m.state(), MailState::Read { .. }))
        {
            for c in self.closing.values_mut() {
                c.unread.remove(id);
            }
        }
    }

    /// The last tell to `agent` that may want something of it, its lead's read closing words
    /// left out.
    pub(crate) fn told_beside_closing(&self, agent: &str) -> Option<DateTime<Utc>> {
        let told = self.told.get(agent).copied();
        match self.closing.get(agent) {
            Some(c) if Some(c.at) == told && c.unread.is_empty() => c.before,
            _ => told,
        }
    }
}
