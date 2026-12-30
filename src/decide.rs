//! Who decides what (#2823): one table, the rows of the board's Rules screen. The `ask`
//! refusals, the check at the end of a turn, the words that come with a question, the screen and
//! the chat's rules for closing a card all ask it, and [`answers`] alone reads `[decide]`.
//! "you" from either file always wins, and so, on a row of the person's, does a word that is
//! neither "you" nor "lead". "lead" hands a row of the person's over only by their own
//! yes: the machine's file, or Save's on the Rules screen to what the repository's default
//! branch says. Where that cannot be known, the row is today's. It changes who is asked and
//! gives no permission: no guard, check or merge mode reads it.
//!
//! Two rule names are close. `deploy or shared environment` is the operator's: a deploy or a
//! shared environment where the repository's rules name nobody. `test environment` is the
//! lead's: a test server those rules leave to the lead.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use toml::Table;

use crate::client::Client;
use crate::event::{ActorKind, Body, Event, Known};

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
    Default,
    /// This computer's fleet.toml.
    Machine,
    Repository,
}

impl Source {
    pub fn words(self) -> &'static str {
        match self {
            Self::BuiltIn => "Built in",
            Self::Default => "Default",
            Self::Machine => "Your settings",
            Self::Repository => "Repository",
        }
    }
}

#[derive(Debug)]
pub struct Row {
    pub decision: &'static str,
    /// Who decides where nothing says otherwise.
    pub who: Who,
    /// The key of `[decide]`; none: nobody can change the row.
    pub key: Option<&'static str>,
    /// How `agents/asks-the-person.md` begins each line of a row of the person's.
    #[allow(dead_code)] // a test holds the role texts to it
    pub listed_as: &'static [&'static str],
    /// The `--rule` names that say a lead's question is of this row.
    pub leads_rules: &'static [&'static str],
    /// The `--rule` names of a row of the person's, which are a lead's once it is handed over.
    pub handed_rules: &'static [&'static str],
}

const fn persons(decision: &'static str, listed_as: &'static [&'static str]) -> Row {
    Row {
        decision,
        who: Who::Person,
        key: None,
        listed_as,
        leads_rules: &[],
        handed_rules: &[],
    }
}

const fn handable(
    decision: &'static str,
    key: &'static str,
    listed_as: &'static [&'static str],
    handed_rules: &'static [&'static str],
) -> Row {
    Row {
        decision,
        who: Who::Person,
        key: Some(key),
        listed_as,
        leads_rules: &[],
        handed_rules,
    }
}

const fn leads(
    decision: &'static str,
    key: &'static str,
    leads_rules: &'static [&'static str],
) -> Row {
    Row {
        decision,
        who: Who::GoalLead,
        key: Some(key),
        listed_as: &[],
        leads_rules,
        handed_rules: &[],
    }
}

/// What `ask` prints under the rule names.
pub const DEPLOY_NAMES: &str = "`deploy or shared environment` is for a deploy or a shared environment where the repository's rules name nobody; `test environment` is for a test server those rules leave to the lead, and raises no card.";

const DEPLOY: &str = "Deploy, rollout";
const TEST_SERVER: &str = "Shared test server";

const ROWS: [Row; 8] = [
    persons(
        "Money, new keys and access",
        &["money, new keys and access"],
    ),
    persons(
        "Publishing in your name, customer data, production",
        &["publishing in their name", "customer data and production"],
    ),
    persons(
        "Weaker protection, loss of unique work",
        &["a weaker protection", "loss of work that is nowhere else"],
    ),
    persons(
        "A new goal, and its end",
        &["a new goal, and the end of one"],
    ),
    handable(
        "What a user sees",
        "user_sees",
        &["what users see and what to build"],
        &["product choice"],
    ),
    handable(
        DEPLOY,
        "deploy",
        &["a merge, a deploy or a rollout"],
        &["deploy or shared environment"],
    ),
    leads(TEST_SERVER, "test_server", &["test environment"]),
    leads(
        "Code design, size of a pull request, cleanup, starting agents",
        "code",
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

/// Whether `rule` is one of the listed names.
pub fn is_listed(rule: &str) -> bool {
    RULES
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case(rule.trim()))
}

/// Whether a card under `rule` asks what users see, what to build, how it looks or its name: the
/// decisions Stats counts as the person's (#2725).
pub fn is_product_choice(rule: &str) -> bool {
    rule.trim().eq_ignore_ascii_case("product choice")
}

/// `[decide]` as the two files of one repository say it. `None`: what that file says cannot be
/// known, so it hands nothing over.
#[derive(Debug, Clone, Default)]
pub struct Said {
    /// This computer's fleet.toml.
    pub machine: Option<Table>,
    /// The repository's, on its default branch.
    pub repo: Option<Table>,
}

fn word<'a>(table: &'a Option<Table>, key: &str) -> Option<&'a str> {
    table.as_ref()?.get(key)?.as_str()
}

fn is_word(value: &toml::Value) -> bool {
    matches!(value.as_str(), Some("you" | "lead"))
}

/// Whether `table` says something of `key` that is neither word.
fn unread(table: &Option<Table>, key: &str) -> bool {
    let value = table.as_ref().and_then(|t| t.get(key));
    value.is_some_and(|v| !is_word(v))
}

/// What the `[decide]` of the fleet.toml `src` says that no row reads, and what becomes of it.
pub fn unknown_words(src: &str) -> Option<String> {
    let decide = src.parse::<Table>().ok()?.remove("decide")?;
    let Some(decide) = decide.as_table() else {
        return Some("[decide] is not a table: nothing of it counts".into());
    };
    let of = |(key, value): (&String, &toml::Value)| {
        let Some(row) = rows().iter().find(|r| r.key == Some(key.as_str())) else {
            return Some(format!("[decide] {key} is no key: it says nothing"));
        };
        let becomes = match row.who {
            Who::Person => "the row is the person's",
            Who::GoalLead => "it says nothing",
        };
        let why = format!("[decide] {key} = {value} is neither \"you\" nor \"lead\": {becomes}");
        (!is_word(value)).then_some(why)
    };
    let said: Vec<String> = decide.iter().filter_map(of).collect();
    (!said.is_empty()).then(|| said.join("; "))
}

impl Said {
    /// Whether the repository's file gives `row` to the lead.
    pub fn repo_gives(&self, row: &Row) -> bool {
        (row.key).is_some_and(|key| word(&self.repo, key) == Some("lead"))
    }

    /// Whether the repository's file says `value` of `key`.
    pub fn repo_says(&self, key: &str, value: &str) -> bool {
        word(&self.repo, key) == Some(value)
    }

    /// Whether this computer's file keeps `row` the person's: "you", or on a row of theirs a
    /// word nobody reads.
    pub fn machine_keeps(&self, row: &Row) -> bool {
        row.key.is_some_and(|key| {
            word(&self.machine, key) == Some("you")
                || row.who == Who::Person && unread(&self.machine, key)
        })
    }

    /// Whether the repository hands a row over that only the person's yes would hand over.
    pub fn waits_for_yes(&self) -> bool {
        rows().iter().any(|r| {
            r.who == Who::Person
                && r.key.is_some_and(|k| {
                    word(&self.repo, k) == Some("lead") && word(&self.machine, k) != Some("lead")
                })
        })
    }

    fn of(&self, row: &Row, yes: &dyn Fn(&Row) -> bool) -> (Who, Source) {
        let Some(key) = row.key else {
            return (row.who, Source::BuiltIn);
        };
        let (machine, repo) = (word(&self.machine, key), word(&self.repo, key));
        if machine == Some("you") {
            return (Who::Person, Source::Machine);
        }
        if repo == Some("you") {
            return (Who::Person, Source::Repository);
        }
        // It may have been meant as "you".
        if row.who == Who::Person && unread(&self.machine, key) {
            return (Who::Person, Source::Machine);
        }
        if row.who == Who::Person && unread(&self.repo, key) {
            return (Who::Person, Source::Repository);
        }
        // Both files known: the one that is not could say "you".
        let known = self.machine.is_some() && self.repo.is_some();
        match () {
            _ if machine == Some("lead") && known => (Who::GoalLead, Source::Machine),
            _ if repo == Some("lead") && known && (row.who == Who::GoalLead || yes(row)) => {
                (Who::GoalLead, Source::Repository)
            }
            _ => (row.who, Source::Default),
        }
    }
}

/// Who decides each row of one repository, and where that is set.
#[derive(Debug, Clone, PartialEq)]
pub struct Answers(Vec<(&'static str, Who, Source)>);

/// Nothing said or known: the table as it stands.
impl Default for Answers {
    fn default() -> Self {
        answers(&Said::default(), &|_| false)
    }
}

/// `yes`: whether the person's newest press on the Rules screen for this repository and row is
/// Save's yes to the goal lead ([`saved_lead`]).
pub fn answers(said: &Said, yes: &dyn Fn(&Row) -> bool) -> Answers {
    let of = |row: &Row| {
        let (who, source) = said.of(row, yes);
        (row.decision, who, source)
    };
    Answers(rows().iter().map(of).collect())
}

impl Answers {
    pub fn rows(&self) -> impl Iterator<Item = (&'static Row, Who, Source)> + '_ {
        (rows().iter().zip(&self.0)).map(|(row, &(_, who, source))| (row, who, source))
    }

    /// The row of a lead that `rule` names: such a question is no card for the operator. "my
    /// lead cannot decide this" names none, whatever `[decide]` says.
    pub fn leads_row(&self, rule: &str) -> Option<&'static Row> {
        let rule = rule.trim();
        let named = |names: &[&str]| names.iter().any(|n| n.eq_ignore_ascii_case(rule));
        (self.rows())
            .find(|(r, who, _)| {
                *who == Who::GoalLead && (named(r.leads_rules) || named(r.handed_rules))
            })
            .map(|(r, ..)| r)
    }
}

/// What `ask` says where the rule it was given names a lead's `row`. A row handed over shares
/// its rule with things that are never handed over, so those are named.
pub fn refusal(row: &Row) -> String {
    let still = match row.who {
        Who::Person => {
            ". What touches production, customer data, money or access, or is a new goal, is still the operator's: ask it with --rule \"my lead cannot decide this\""
        }
        Who::GoalLead => "",
    };
    format!(
        "nothing was raised: \"{}\" is the {}'s to decide, not the operator's. Decide it, or ask the coordinator: agent-fleet tell coordinator ASK <ref> \"<question>\"{still}",
        row.decision,
        Who::GoalLead.words().to_lowercase()
    )
}

/// How the question of Save's press on `row` begins; the word it was saved as follows.
pub fn press_begins(slug: &str, row: &Row) -> String {
    format!("Change who decides \"{}\" in {slug} to ", row.decision)
}

/// Whether the newest of the person's presses in `log`, the log's questions and answers in its
/// order, is a yes to what is looked for. `press`: none for a question that is no such press,
/// else whether it asks for that very thing.
pub fn newest_press_is_yes(log: &[Event], press: impl Fn(&str) -> Option<bool>) -> bool {
    let mut presses = HashMap::new();
    let mut last = false;
    for e in log {
        let Body::Known(body) = &e.body else { continue };
        match body {
            // Only the hub writes a press's question, as the host: an agent's card with the
            // same words, answered yes, is no Save.
            Known::AskRaised(a)
                if e.actor.kind == ActorKind::Host && a.rule.as_deref() == Some(PRESS_RULE) =>
            {
                if let Some(wanted) = press(&a.question) {
                    presses.insert(e.id.as_str(), wanted);
                }
            }
            // Only the board writes as the person: a host's token cannot.
            Known::AskAnswered(a)
                if e.actor.kind == ActorKind::Human && e.actor.id == crate::event::BOARD_ACTOR =>
            {
                if let Some(wanted) = e.re.as_deref().and_then(|re| presses.get(re)) {
                    last = *wanted && a.approve;
                }
            }
            _ => {}
        }
    }
    last
}

/// The `--rule` under which a press on the Rules screen is recorded.
pub const PRESS_RULE: &str = "merge approval";

/// Whether the newest press for `row` of `slug` is Save's yes to the goal lead.
pub fn saved_lead(log: &[Event], slug: &str, row: &Row) -> bool {
    let begins = press_begins(slug, row);
    let lead = format!("\"{}\":", Who::GoalLead.words());
    newest_press_is_yes(log, |q| {
        q.strip_prefix(&begins).map(|w| w.starts_with(&lead))
    })
}

fn decide_of(src: &str) -> Option<Table> {
    match src.parse::<Table>().ok()?.remove("decide") {
        None => Some(Table::new()),
        Some(toml::Value::Table(t)) => Some(t),
        Some(_) => None,
    }
}

/// What the two files say now: this computer's in `machine`, and the one on the default branch
/// of `checkout`, as last fetched. No checkout, or one that does not say which branch is the
/// default, leaves the repository's unknown. `on`: [`crate::writers::WRITERS_ON`]; off,
/// nothing is read and every row is today's.
pub fn said(machine: Option<&Path>, checkout: Option<&Path>, on: bool) -> Said {
    if !on {
        return Said::default();
    }
    let machine = machine.and_then(
        |dir| match std::fs::read_to_string(dir.join("fleet.toml")) {
            Ok(src) => decide_of(&src),
            Err(e) => (e.kind() == std::io::ErrorKind::NotFound).then(Table::new),
        },
    );
    let repo = checkout.and_then(|dir| {
        let git = |args: &[&str]| crate::worktree::git(dir, args);
        let base = git(&["rev-parse", "--abbrev-ref", "origin/HEAD"])?;
        let file = ".agent-fleet/fleet.toml";
        // The path from the root, as `show` takes it, also where the checkout is below it.
        if git(&["ls-tree", "--full-tree", &base, "--", file])?.is_empty() {
            return Some(Table::new());
        }
        decide_of(&git(&["show", &format!("{base}:{file}")])?)
    });
    Said { machine, repo }
}

/// How long an asker waits for the log: the check at the end of a turn has little time.
const LOG_LIMIT: Duration = Duration::from_secs(2);

/// [`answers`] for one that is not the hub: the files of this computer, and the hub's log where
/// the person's yes is what counts. A log that does not come hands nothing over. `on`: as
/// [`said`] has it.
pub async fn asked(
    client: &Client,
    machine: Option<&Path>,
    repo: Option<(&str, &Path)>,
    on: bool,
) -> Answers {
    // Git blocks: on a thread of its own, so that a caller's time limit can cut the wait.
    let machine = machine.map(Path::to_path_buf);
    let checkout = repo.map(|(_, checkout)| checkout.to_path_buf());
    let read = move || said(machine.as_deref(), checkout.as_deref(), on);
    let said = tokio::task::spawn_blocking(read).await.unwrap_or_default();
    let log = match said.waits_for_yes() {
        true => {
            let types = ["ask.raised", "ask.answered"];
            let read = client.events_of(&types, None);
            let read = tokio::time::timeout(LOG_LIMIT, read).await;
            read.ok().and_then(Result::ok).unwrap_or_default()
        }
        false => Vec::new(),
    };
    let slug = repo.map_or("", |(slug, _)| slug);
    answers(&said, &|row| saved_lead(&log, slug, row))
}

/// The rows of `who` as words, `DEPLOY` apart: its sentence names the merge too.
fn decisions_of(answers: &Answers, who: Who) -> Vec<String> {
    (answers.rows())
        .filter(|(r, w, _)| *w == who && r.decision != DEPLOY)
        .map(|(r, ..)| match r.decision {
            TEST_SERVER if who == Who::GoalLead => format!(
                "the {}, as the repository's rules say",
                r.decision.to_lowercase()
            ),
            d => d.to_lowercase(),
        })
        .collect()
}

/// What a lead or the coordinator is told about what is theirs, where it matters: at the end of
/// a turn that leaves the operator a step, and by the host to a program that has no such check.
pub fn whose_it_is(root: bool, answers: &Answers) -> String {
    let unsure = match root {
        // The root is the coordinator: it asks who runs the work.
        true => {
            "ask the lead of the work (`agent-fleet tell <lead> ASK <ref> \"<question>\"`); where there is none, decide it and say what you decided;"
        }
        false => "ask the coordinator (`agent-fleet tell coordinator ASK <ref> \"<question>\"`)",
    };
    let mut leads = decisions_of(answers, Who::GoalLead);
    let deploy_is_leads =
        (answers.rows()).any(|(r, who, _)| r.decision == DEPLOY && who == Who::GoalLead);
    let merge = if deploy_is_leads {
        leads.push(DEPLOY.to_lowercase());
        "a merge"
    } else {
        "a merge, a deploy or a rollout"
    };
    let leads = match leads.join("; ") {
        rows if rows.is_empty() => rows,
        rows => format!(" ({rows})"),
    };
    format!(
        "The operator decides only: {}; and {merge}, unless the repository's rules say who does it. All else{leads} is a lead's: decide it, do it and say what you decided. Not sure: {unsure}{} never the operator.",
        decisions_of(answers, Who::Person).join("; "),
        if root { "" } else { "," },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, Envelope};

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

    /// The shipped brief and the Stop text give one answer on deploys.
    #[test]
    fn the_brief_and_this_table_agree_on_deploys() {
        let words = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
        let same = "unless the repository's rules say who does it";
        for text in [
            crate::setup::BRIEF,
            &whose_it_is(false, &Answers::default()),
        ] {
            let text = words(text);
            assert!(text.contains("deploy") && text.contains(same), "{text}");
        }
    }

    #[test]
    fn the_coordinator_is_not_told_to_ask_itself() {
        let answers = Answers::default();
        assert!(whose_it_is(false, &answers).contains("ask the coordinator"));
        let root = whose_it_is(true, &answers);
        assert!(root.contains("ask the lead of the work") && !root.contains("ask the coordinator"));
    }

    #[test]
    fn a_leads_row_is_never_the_operators_and_no_chat_closes_it() {
        let answers = Answers::default();
        for row in rows() {
            assert_eq!(row.who == Who::Person, !row.listed_as.is_empty());
            assert_eq!(
                !row.handed_rules.is_empty(),
                row.who == Who::Person && row.key.is_some()
            );
            for rule in row.leads_rules {
                assert_eq!(
                    answers.leads_row(rule).map(|r| r.decision),
                    Some(row.decision)
                );
                assert!(!chat_may_close(rule) && !suggested().contains(rule));
            }
        }
        assert!(answers.leads_row(" Cleanup ").is_some());
        for rule in [
            "money",
            "product choice",
            "deploy or shared environment",
            "anything else",
        ] {
            assert!(answers.leads_row(rule).is_none(), "{rule}");
        }
    }

    fn table(src: &str) -> Option<Table> {
        Some(src.parse().unwrap())
    }

    /// Who decides `key`, where the files say `machine` and `repo` and the press is `yes`.
    fn who(machine: Option<&str>, repo: Option<&str>, yes: bool, key: &str) -> (Who, Source) {
        let said = Said {
            machine: machine.and_then(table),
            repo: repo.and_then(table),
        };
        let found = answers(&said, &|_| yes);
        let found = found.rows().find(|(r, ..)| r.key == Some(key));
        let (_, who, source) = found.unwrap();
        (who, source)
    }

    #[test]
    fn you_from_either_file_always_wins_and_only_the_persons_yes_hands_over() {
        for key in ["user_sees", "deploy", "test_server", "code"] {
            let (you, lead) = (format!("{key} = \"you\""), format!("{key} = \"lead\""));
            let person = |m, r| who(m, r, true, key).0 == Who::Person;
            assert!(person(Some(&you), Some(&lead)), "{key}");
            assert!(person(Some(&lead), Some(&you)), "{key}");
            // Also where the other file cannot be known.
            assert!(
                person(Some(&you), None) && person(None, Some(&you)),
                "{key}"
            );
        }
        for key in ["user_sees", "deploy"] {
            let lead = format!("{key} = \"lead\"");
            let l = Some(lead.as_str());
            let none = Some("");
            assert_eq!(who(l, none, false, key), (Who::GoalLead, Source::Machine));
            assert_eq!(who(none, l, true, key), (Who::GoalLead, Source::Repository));
            for (machine, repo, yes) in [
                // A repository's file alone.
                (none, l, false),
                // A yes with nothing on the default branch.
                (none, none, true),
                // A file that cannot be known could say "you".
                (l, None, true),
                (None, l, true),
            ] {
                let got = who(machine, repo, yes, key);
                assert_eq!(got, (Who::Person, Source::Default), "{machine:?} {repo:?}");
            }
        }
        // A word that is neither, in either file, over the other's "lead".
        for key in ["user_sees", "deploy"] {
            let lead = format!("{key} = \"lead\"");
            for said in ["\"You\"", "\"yuo\"", "1", "true"] {
                let odd = format!("{key} = {said}");
                let (l, o) = (Some(lead.as_str()), Some(odd.as_str()));
                assert_eq!(
                    who(l, o, true, key),
                    (Who::Person, Source::Repository),
                    "{odd}"
                );
                assert_eq!(
                    who(o, l, true, key),
                    (Who::Person, Source::Machine),
                    "{odd}"
                );
            }
        }
        for key in ["test_server", "code"] {
            assert_eq!(
                who(None, None, false, key),
                (Who::GoalLead, Source::Default)
            );
        }
        // No key names a built-in row.
        let all = "money = \"lead\"\ngoal = \"lead\"";
        let said = Said {
            machine: table(all),
            repo: table(all),
        };
        let found = answers(&said, &|_| true);
        for (row, who, source) in found.rows().filter(|(r, ..)| r.key.is_none()) {
            assert_eq!(
                (who, source),
                (Who::Person, Source::BuiltIn),
                "{}",
                row.decision
            );
        }
        assert_eq!(found.rows().filter(|(r, ..)| r.key.is_none()).count(), 4);
    }

    #[test]
    fn a_handed_row_moves_the_question_and_the_words_and_nothing_else() {
        let said = Said {
            machine: table("user_sees = \"lead\"\ndeploy = \"lead\"\ncode = \"you\""),
            repo: table(""),
        };
        let answers = answers(&said, &|_| false);
        assert!(answers.leads_row("product choice").is_some());
        assert!(answers.leads_row("deploy or shared environment").is_some());
        assert!(answers.leads_row("cleanup").is_none());
        for row in rows().iter().filter(|r| r.key.is_some()) {
            let said = refusal(row);
            let handed = row.who == Who::Person;
            assert_eq!(
                said.contains("my lead cannot decide this"),
                handed,
                "{said}"
            );
        }
        // A merge is asked by the merge mode, and a lead can always pass a question up.
        for rule in ["merge approval", "my lead cannot decide this", "money"] {
            assert!(answers.leads_row(rule).is_none(), "{rule}");
        }
        let text = whose_it_is(false, &answers);
        let (persons, rest) = text.split_once("All else").unwrap();
        assert!(persons.contains("code design") && !persons.contains("what a user sees"));
        assert!(persons.contains("and a merge, unless"), "{persons}");
        assert!(rest.contains("what a user sees") && rest.contains("deploy, rollout"));
        let said = Said {
            machine: table("code = \"you\"\ntest_server = \"you\""),
            repo: table(""),
        };
        let none = super::answers(&said, &|_| false);
        let text = whose_it_is(false, &none);
        assert!(
            text.contains("All else is a lead's") && !text.contains("()"),
            "{text}"
        );
    }

    #[test]
    fn a_word_or_key_no_row_reads_is_named() {
        let known = "[decide]\ncode = \"you\"\ndeploy = \"lead\"";
        assert_eq!(unknown_words(known), None);
        let odd = "[decide]\ncode = \"yuo\"\ndeploy = 7\nmoney = \"you\"";
        let said = unknown_words(odd).unwrap();
        assert!(
            said.contains("code = \"yuo\"") && said.contains("it says nothing"),
            "{said}"
        );
        assert!(
            said.contains("deploy = 7") && said.contains("the person's"),
            "{said}"
        );
        assert!(said.contains("money is no key"), "{said}");
    }

    /// The log of one Save of `word` for `row`, answered by the person or by an agent.
    fn press(slug: &str, row: &Row, word: &str, by_person: bool) -> [Event; 2] {
        let actor = |kind, id: &str| Actor {
            kind,
            id: id.into(),
        };
        let event = |actor, body: Known| {
            let e = Envelope::new(actor, "shop", body);
            Envelope {
                id: e.id,
                v: e.v,
                ts: e.ts,
                actor: e.actor,
                project: e.project,
                task: e.task,
                re: e.re,
                body: Body::Known(e.body),
            }
        };
        let raised = serde_json::json!({
            "question": format!("{}\"{word}\": u at h.", press_begins(slug, row)),
            "rule": PRESS_RULE,
        });
        let raised = Known::AskRaised(serde_json::from_value(raised).unwrap());
        let raised = event(actor(ActorKind::Host, "host:h"), raised);
        let by = match by_person {
            true => actor(ActorKind::Human, crate::event::BOARD_ACTOR),
            false => actor(ActorKind::Agent, "agent:h/s/a"),
        };
        let answered = serde_json::json!({"answer": "yes", "approve": true, "msg": "m"});
        let answered = Known::AskAnswered(serde_json::from_value(answered).unwrap());
        let mut answered = event(by, answered);
        answered.re = Some(raised.id.clone());
        [raised, answered]
    }

    #[test]
    fn the_newest_press_of_the_person_for_the_row_is_the_yes() {
        let [sees, deploy] =
            ["user_sees", "deploy"].map(|k| rows().iter().find(|r| r.key == Some(k)).unwrap());
        let mut log = press("o/shop", sees, "Goal lead", true).to_vec();
        assert!(saved_lead(&log, "o/shop", sees));
        assert!(!saved_lead(&log, "o/shop", deploy) && !saved_lead(&log, "o/other", sees));
        log.extend(press("o/shop", sees, "Goal lead", false));
        assert!(saved_lead(&log, "o/shop", sees));
        // An agent's card with a press's words, answered yes by the person.
        let mut card = press("o/shop", deploy, "Goal lead", true);
        card[0].actor.kind = ActorKind::Agent;
        card[0].actor.id = "agent:h/s/a".into();
        assert!(!saved_lead(&card, "o/shop", deploy));
        log.extend(press("o/shop", sees, "You", true));
        assert!(!saved_lead(&log, "o/shop", sees));
        assert!(!saved_lead(
            &press("o/shop", deploy, "Goal lead", false),
            "o/shop",
            deploy
        ));
    }
}
