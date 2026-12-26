//! What a price needs beyond the four counts (#1721): kept per answer as it is read, and summed
//! into `billing` of each model of a report. An answer read before the ledger kept it has none,
//! and then neither has any sum it is in.

use anyhow::Result;
use rusqlite::params;
use serde_json::Value;

use super::{Ledger, label};
use crate::event::{TokenBilling, TokensAbove, TokensOffList};

/// The columns a ledger made before them gets.
const COLUMNS: [&str; 4] = [
    "billed INTEGER",
    "long INTEGER",
    "off TEXT",
    "prompt INTEGER",
];

/// Adds what an older ledger lacks. A rolled back binary names the columns it writes, so these
/// do not stop it.
pub(super) fn migrate(db: &rusqlite::Connection) -> Result<()> {
    for column in COLUMNS {
        match db.execute_batch(&format!("ALTER TABLE answers ADD COLUMN {column}")) {
            Err(e) if !e.to_string().contains("duplicate column name") => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

/// Why a claude answer is not billed at list price, from its `usage`: the one word of it that
/// comes first of `batch`, `fast` and `region`, else a tier or speed with a name of its own.
pub(super) fn claude_off_list(usage: &Value) -> Option<String> {
    let said = |k: &str| label(&usage[k]).filter(|w| w != "standard" && w != "not_available");
    let (tier, speed) = (said("service_tier"), said("speed"));
    if tier.as_deref() == Some("batch") {
        return tier;
    }
    if speed.as_deref() == Some("fast") {
        return speed;
    }
    if said("inference_geo").is_some_and(|g| g != "global") {
        return Some("region".into());
    }
    speed.or(tier)
}

/// Why the answers of a Codex thread at this service tier are not billed at list price.
pub(super) fn codex_off_list(tier: &str) -> Option<String> {
    match tier {
        "default" | "standard" | "auto" => None,
        "priority" => Some("fast".into()),
        other => Some(other.into()),
    }
}

/// The counts of one group of answers: input, cache write, its long part, cache read, output.
#[derive(Default, Clone, Copy)]
struct Part {
    n: [u64; 5],
    /// A cache write among them whose lifetime nobody told.
    untold: bool,
}

impl Part {
    fn add(&mut self, o: Part) {
        for (a, b) in self.n.iter_mut().zip(o.n) {
            *a = a.saturating_add(b);
        }
        self.untold |= o.untold;
    }

    fn long(&self) -> Option<u64> {
        (!self.untold).then_some(self.n[2])
    }
}

impl Ledger {
    /// What a price needs of the answers of one model and effort under `key` of `answers`, all
    /// of which were read with it.
    pub(super) fn billing(
        &self,
        key: &str,
        range: (&str, &str, i64, i64),
        model: &str,
        effort: Option<&str>,
    ) -> Result<TokenBilling> {
        let size = self.table.priced_apart_above(model);
        let mut q = self.db.prepare_cached(&format!(
            "SELECT off, COALESCE(prompt, 0) > ?7 AS big, SUM(input), SUM(cache_write),
                    SUM(long), SUM(cache_read), SUM(output),
                    MAX(COALESCE(cache_write, 0) > 0 AND long IS NULL)
             FROM answers WHERE {key} AND gap IS NULL AND model = ?5 AND effort IS ?6
             GROUP BY off, big ORDER BY off, big"
        ))?;
        let (agent, task, from, to) = range;
        let above_what = size.map_or(i64::MAX, |s| s as i64);
        let mut rows = q.query(params![agent, task, from, to, model, effort, above_what])?;
        let (mut listed, mut above) = (Part::default(), Part::default());
        let mut off: Vec<(String, Part)> = Vec::new();
        while let Some(r) = rows.next()? {
            let mut part = Part::default();
            for (i, n) in part.n.iter_mut().enumerate() {
                *n = r.get::<_, Option<i64>>(i + 2)?.unwrap_or(0).max(0) as u64;
            }
            part.untold = r.get::<_, i64>(7)? != 0;
            match r.get::<_, Option<String>>(0)? {
                Some(why) => match off.last_mut().filter(|(w, _)| *w == why) {
                    Some((_, sum)) => sum.add(part),
                    None => off.push((why, part)),
                },
                None => {
                    listed.add(part);
                    if r.get::<_, bool>(1)? {
                        above.add(part);
                    }
                }
            }
        }
        Ok(TokenBilling {
            cache_write_long: listed.long(),
            above: size
                .map(|prompt_over| TokensAbove {
                    prompt_over,
                    input: Some(above.n[0]),
                    cache_write: Some(above.n[1]),
                    cache_write_long: above.long(),
                    cache_read: Some(above.n[3]),
                    output: Some(above.n[4]),
                })
                .into_iter()
                .collect(),
            off_list: off
                .into_iter()
                .map(|(why, p)| TokensOffList {
                    why,
                    input: Some(p.n[0]),
                    cache_write: Some(p.n[1]),
                    cache_read: Some(p.n[3]),
                    output: Some(p.n[4]),
                })
                .collect(),
        })
    }
}
