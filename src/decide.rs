//! Who decides what (#2823): one table, the rows of the board's Rules screen. The `ask`
//! refusals, the check at the end of a turn, the words that come with a question and the chat's
//! rules for closing a card all ask it. A repository may only have the person asked more often,
//! never less.

/// Who decides the things of a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    Person,
    GoalLead,
}

impl Who {
    pub fn words(self) -> &'static str {
        match self {
            Self::Person => "You",
            Self::GoalLead => "Goal lead",
        }
    }
}

/// Where a row is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Nobody can change it.
    BuiltIn,
    Repository,
}

// The board's Rules screen reads the words and the sources (#2823, part 14).
#[allow(dead_code)]
impl Source {
    pub fn words(self) -> &'static str {
        match self {
            Self::BuiltIn => "Built in",
            Self::Repository => "Repository",
        }
    }
}

#[derive(Debug)]
#[allow(dead_code)] // `source` is for the board's Rules screen (#2823, part 14).
pub struct Row {
    pub decision: &'static str,
    pub who: Who,
    pub source: Source,
    /// How `agents/asks-the-person.md` begins each line of a row of the person's.
    pub listed_as: &'static [&'static str],
    /// The `--rule` names that say a lead's question is of this row.
    pub leads_rules: &'static [&'static str],
}

const fn persons(
    decision: &'static str,
    source: Source,
    listed_as: &'static [&'static str],
) -> Row {
    Row {
        decision,
        who: Who::Person,
        source,
        listed_as,
        leads_rules: &[],
    }
}

const fn leads(decision: &'static str, leads_rules: &'static [&'static str]) -> Row {
    Row {
        decision,
        who: Who::GoalLead,
        source: Source::Repository,
        listed_as: &[],
        leads_rules,
    }
}

const ROWS: [Row; 7] = [
    persons(
        "Money, new keys and access",
        Source::BuiltIn,
        &["money, new keys and access"],
    ),
    persons(
        "Publishing in your name, customer data, production",
        Source::BuiltIn,
        &["publishing in their name", "customer data and production"],
    ),
    persons(
        "Weaker protection, loss of unique work",
        Source::BuiltIn,
        &["a weaker protection", "loss of work that is nowhere else"],
    ),
    persons(
        "A new goal, and its end",
        Source::BuiltIn,
        &["a new goal, and the end of one"],
    ),
    persons(
        "What a user sees",
        Source::Repository,
        &["what users see and what to build"],
    ),
    leads("Shared test server, rollout", &["test environment"]),
    leads(
        "Code design, size of a pull request, cleanup, starting agents",
        &[
            "code design",
            "pull request size",
            "cleanup",
            "starting agents",
        ],
    ),
];

/// The table, in the order the Rules screen shows it. Merges go by the repository's merge rule,
/// which is not a row.
pub fn rows() -> &'static [Row] {
    &ROWS
}

/// The rules by which a question is the operator's, as `ask` names them, each with whether a
/// chat answer somebody else writes down may close a card under it (#2173). A suggestion: any
/// other name is taken, and no chat closes its card.
const RULES: [(&str, bool); 10] = [
    ("my lead cannot decide this", true),
    ("merge approval", false),
    ("deploy or shared environment", false),
    ("money", false),
    ("deleting or irreversible", false),
    ("sending or publishing outside", false),
    ("access or login", false),
    ("personal or customer data", false),
    ("product choice", true),
    ("fleet settings or guards", false),
];

pub fn suggested() -> Vec<&'static str> {
    RULES.iter().map(|(name, _)| *name).collect()
}

/// Whether a chat may close a card of this rule. An allow list: merge approval, deploy, money,
/// deleting, sending outside, access, personal data, fleet settings, an unknown rule and none all
/// wait for a press.
pub fn chat_may_close(rule: &str) -> bool {
    RULES
        .iter()
        .any(|(name, chat)| *chat && name.eq_ignore_ascii_case(rule))
}

/// The row of a lead that `rule` names: such a question is no card for the operator.
pub fn leads_row(rule: &str) -> Option<&'static Row> {
    let rule = rule.trim();
    (rows().iter()).find(|r| r.leads_rules.iter().any(|n| n.eq_ignore_ascii_case(rule)))
}

fn decisions_of(who: Who) -> String {
    let of: Vec<String> = (rows().iter())
        .filter(|r| r.who == who)
        .map(|r| r.decision.to_lowercase())
        .collect();
    of.join("; ")
}

/// What a lead or the coordinator is told about what is theirs, where it matters: at the end of
/// a turn that leaves the operator a step, and by the host to a program that has no such check.
pub fn whose_it_is() -> String {
    format!(
        "The operator decides only: {}; and a merge where the repository's rules say so. All else ({}) is a lead's: decide it, do it and say what you decided. Not sure: ask the coordinator (`agent-fleet tell coordinator ASK <ref> \"<question>\"`), never the operator.",
        decisions_of(Who::Person),
        decisions_of(Who::GoalLead),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One list: the role texts' and this table.
    #[test]
    fn the_role_texts_list_is_this_table() {
        let listed: Vec<&str> = include_str!("../agents/asks-the-person.md")
            .lines()
            .filter_map(|l| l.strip_prefix("- "))
            .collect();
        let of_rows: Vec<&str> = (rows().iter())
            .flat_map(|r| r.listed_as.iter().copied())
            .collect();
        assert_eq!(listed.len(), of_rows.len(), "{listed:?}");
        for (line, begins) in listed.iter().zip(of_rows) {
            assert!(line.starts_with(begins), "{line:?} is not {begins:?}");
        }
    }

    #[test]
    fn a_leads_row_is_never_the_operators_and_no_chat_closes_it() {
        for row in rows() {
            assert_eq!(row.who == Who::Person, !row.listed_as.is_empty());
            for rule in row.leads_rules {
                assert_eq!(leads_row(rule).map(|r| r.decision), Some(row.decision));
                assert!(!chat_may_close(rule) && !suggested().contains(rule));
            }
        }
        assert!(leads_row(" Cleanup ").is_some());
        assert!(leads_row("money").is_none() && leads_row("anything else").is_none());
    }
}
