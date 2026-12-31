//! The line to a lead about an agent that has rested for long beside its own open pull request
//! (#3185): it may go, or what is still missing for that. It lets nobody go, and unlike the rings
//! of `due` it offers no work: it asks for neither room, quota nor a piece nobody has.

use super::*;

/// The line comes when an agent has rested this long: longer than a night, since one that rests
/// a night is often woken in the morning for a small step on the same pull request.
const RESTED: Duration = Duration::hours(12);

/// The lines that are due, one for each lead, and the ledger once they are said: once for an agent
/// and its pull request. `mine`: the leads this host tells.
pub fn let_go(
    s: &State,
    mine: &dyn Fn(&str) -> bool,
    mut ledger: Ledger,
    now: DateTime<Utc>,
) -> (Vec<Ring>, Ledger) {
    let mut lines: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let open = |pr: &str| matches!(s.prs.get(pr), Some(PrLifecycle::Open(_)));
    (ledger.let_go).retain(|id, pr| s.agents.may_be_remembered(id, now) && open(pr));
    for (id, a, lead) in implementers(s) {
        // Its own stop counts: a blocker may be older than that.
        let Some(r) = rest(s, id, now).filter(|_| now - a.since >= RESTED) else {
            continue;
        };
        // Every other rest says itself who has to act.
        if !matches!(r.why, Why::Free | Why::Full | Why::Held(_)) || s.retire_open(id) {
            continue;
        }
        // Its lead said so itself.
        if s.kept(id, now).is_some() {
            continue;
        }
        let Some(pr) = OnPrs::read(s, id).judged_ready() else {
            continue;
        };
        if ledger.let_go.get(id).is_some_and(|said| said == pr) {
            continue;
        }
        let to = match (s.agents.contains_key(&lead), s.coordinator()) {
            (true, _) => lead.as_str(),
            (false, Some(root)) => root,
            (false, None) => continue,
        };
        if !mine(to) {
            continue;
        }
        ledger.let_go.insert(id.to_string(), pr.to_string());
        ledger.named.insert(pr.to_string(), now);
        let line = text(s, id, a.since, pr, &r.why, &lead, now);
        lines.entry(to.to_string()).or_default().push(line);
    }
    let rings = lines.into_iter().map(|(to, lines)| Ring {
        reference: format!("rest:{}", short(&to)),
        text: lines.join(". "),
        to,
    });
    (rings.collect(), ledger)
}

/// What a lead can do about `id`. No title: a pull request is its number, a task its id.
fn text(
    s: &State,
    id: &str,
    since: DateTime<Utc>,
    pr: &str,
    why: &Why,
    lead: &str,
    now: DateTime<Utc>,
) -> String {
    let who = short(id);
    let since = since.format("%-d %b %H:%MZ");
    let held = match why {
        Why::Held(what) => format!(" ({what}). If that is meant, nothing is to do; if not"),
        _ => String::new(),
    };
    // The one judge of a lead's retire, so the line sends nobody into a refusal it knows of.
    let missing = crate::idle::cleanup_missing(s, id, lead, now);
    let then = match crate::idle::cleanup_refused(s, id) {
        _ if !missing.is_empty() => {
            format!("to let it go, this is missing: {}", missing.join("; "))
        }
        Some(refused) => format!("the cleanup wanted to take it and was refused: {refused}"),
        None => format!(
            "nothing on record keeps it, so it may go: `agent-fleet retire {who}`; its host still \
             looks at its worktree and at GitHub, and the pull request stays open"
        ),
    };
    let link = if held.is_empty() { ":" } else { "," };
    format!("{who} has rested since {since}, its READY for {pr} has its yes{held}{link} {then}")
}

#[cfg(test)]
mod tests;
