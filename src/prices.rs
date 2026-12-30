//! What token counts cost at list price (#1721). The table is `prices.toml`, a machine may
//! replace a row in its fleet.toml, and nothing is fetched. Money is worked out where it is
//! shown, never kept, so a corrected table corrects the past too. What has no price is never 0
//! and never another model's: the figure says it is not the whole, or that it is unknown.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::state::TokenCount;

const BUILT_IN: &str = include_str!("prices.toml");

/// USD per million tokens. An absent rate is one the page does not give.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    input: f64,
    cache_write: Option<f64>,
    cache_write_long: Option<f64>,
    cache_read: Option<f64>,
    output: f64,
    /// The rates of a request whose prompt is above `prompt_over`.
    above: Option<Above>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Above {
    prompt_over: u64,
    input: f64,
    cache_write: Option<f64>,
    cache_write_long: Option<f64>,
    cache_read: Option<f64>,
    output: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    source: Vec<Source>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    #[allow(dead_code)]
    page: String,
    read: String,
    models: BTreeMap<String, Row>,
}

pub struct Table {
    /// The day the pages were read, the latest of them.
    pub read: String,
    /// The models whose row this machine's fleet.toml gives.
    pub own: BTreeSet<String>,
    rows: BTreeMap<String, Row>,
}

impl Table {
    /// The table of the repository, with `own` rows from a fleet.toml's `[prices]` over it.
    pub fn load(own: Option<toml::Value>) -> Result<Self> {
        let file: File = toml::from_str(BUILT_IN).context("src/prices.toml")?;
        let mut table = Table {
            read: String::new(),
            own: BTreeSet::new(),
            rows: BTreeMap::new(),
        };
        for source in file.source {
            table.read = table.read.max(source.read);
            table.rows.extend(source.models);
        }
        if let Some(own) = own {
            let own: BTreeMap<String, Row> = own.try_into().context("[prices] in fleet.toml")?;
            table.own = own.keys().cloned().collect();
            table.rows.extend(own);
        }
        Ok(table)
    }

    /// The list price of a million output tokens of `model`, in dollars.
    pub fn output_rate(&self, model: &str) -> Option<f64> {
        Some(self.rows.get(model)?.output)
    }

    /// The prompt size above which `model`'s requests have rates of their own.
    pub fn priced_apart_above(&self, model: &str) -> Option<u64> {
        Some(self.rows.get(model)?.above.as_ref()?.prompt_over)
    }
}

/// Why some tokens have no price.
const NO_ROW: &str = "a model the price table does not know";
const NOT_SAID: &str = "counted before prices were";
const NO_RATE: &str = "a rate the table does not have";
const OTHER_SIZE: &str = "counted by a prompt size the table does not have";
const NOT_TOLD: &str = "a count, or how long a cache write was kept, that a program does not tell";

/// The price of some counts: what could be priced, and why that is not all of it.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Cost {
    /// List price of the tokens that have one.
    pub usd: f64,
    /// How many tokens `usd` is of.
    pub priced: u64,
    /// Why the true figure is higher, or is not known.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub short: BTreeSet<&'static str>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub unknown_models: BTreeSet<String>,
    /// Tokens not at list price, and the words their writer gave for it.
    pub off_list: u64,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub off_list_why: BTreeSet<String>,
}

/// New input, cache write, the long part of it, cache read, output.
#[derive(Debug, Clone, Copy, Default)]
struct Part {
    input: u64,
    write: u64,
    long: u64,
    read: u64,
    output: u64,
}

impl Part {
    fn of(n: [Option<u64>; 5]) -> Self {
        let [input, write, long, read, output] = n.map(Option::unwrap_or_default);
        Self {
            input,
            write,
            long,
            read,
            output,
        }
    }

    fn add(self, o: Self) -> Self {
        self.with(o, u64::saturating_add)
    }

    fn less(self, o: Self) -> Self {
        self.with(o, u64::saturating_sub)
    }

    fn with(self, o: Self, f: fn(u64, u64) -> u64) -> Self {
        Self {
            input: f(self.input, o.input),
            write: f(self.write, o.write),
            long: f(self.long, o.long),
            read: f(self.read, o.read),
            output: f(self.output, o.output),
        }
    }

    fn tokens(self) -> u64 {
        [self.input, self.write, self.read, self.output]
            .into_iter()
            .fold(0, u64::saturating_add)
    }
}

/// The rates of one size of request.
struct Rates {
    input: f64,
    write: Option<f64>,
    long: Option<f64>,
    read: Option<f64>,
    output: f64,
}

impl Cost {
    pub fn add(&mut self, c: &TokenCount, table: &Table) {
        let all = [c.input, c.cache_write, None, c.cache_read, c.output];
        let total = Part::of(all);
        let Some(b) = &c.billing else {
            if total.tokens() > 0 {
                self.short.insert(NOT_SAID);
            }
            return;
        };
        if [c.input, c.cache_write, c.cache_read, c.output].contains(&None) {
            self.short.insert(NOT_TOLD);
        }
        let mut off = Part::default();
        for o in &b.off_list {
            let part = Part::of([o.input, o.cache_write, None, o.cache_read, o.output]);
            off = off.add(part);
            self.off_list = self.off_list.saturating_add(part.tokens());
            self.off_list_why.insert(o.why.clone());
        }
        let mut listed = total.less(off);
        listed.long = b.cache_write_long.unwrap_or(0).min(listed.write);
        let Some(row) = table.rows.get(&c.model) else {
            if listed.tokens() > 0 {
                self.short.insert(NO_ROW);
                self.unknown_models.insert(c.model.clone());
            }
            return;
        };
        let size = row.above.as_ref().map(|a| a.prompt_over);
        let (mut big, mut other) = (Part::default(), Part::default());
        for a in &b.above {
            let part = Part::of([
                a.input,
                a.cache_write,
                a.cache_write_long,
                a.cache_read,
                a.output,
            ]);
            if Some(a.prompt_over) == size {
                big = big.add(part);
            } else {
                other = other.add(part);
            }
        }
        if other.tokens() > 0 {
            self.short.insert(OTHER_SIZE);
        }
        // Counted by another size, or none: which requests were above this one is not known, and
        // their rates are the higher ones.
        if size.is_some_and(|s| !b.above.iter().any(|a| a.prompt_over == s)) {
            self.short.insert(OTHER_SIZE);
        }
        let base = listed.less(big).less(other);
        let two_lifetimes = |r: &Rates| r.long.is_some() && r.long != r.write;
        let base_rates = Rates {
            input: row.input,
            write: row.cache_write,
            long: row.cache_write_long,
            read: row.cache_read,
            output: row.output,
        };
        if b.cache_write_long.is_none() && listed.write > 0 && two_lifetimes(&base_rates) {
            self.short.insert(NOT_TOLD);
        }
        self.at(base, &base_rates);
        if let Some(a) = &row.above {
            let rates = Rates {
                input: a.input,
                write: a.cache_write,
                long: a.cache_write_long,
                read: a.cache_read,
                output: a.output,
            };
            self.at(big, &rates);
        }
    }

    fn at(&mut self, p: Part, r: &Rates) {
        let long = p.long.min(p.write);
        for (n, rate) in [
            (p.input, Some(r.input)),
            (p.write - long, r.write),
            // With no rate of its own, a longer write costs at least the shorter one.
            (long, r.long.or(r.write)),
            (p.read, r.read),
            (p.output, Some(r.output)),
        ] {
            match rate {
                Some(rate) => {
                    self.usd += n as f64 * rate / 1e6;
                    self.priced = self.priced.saturating_add(n);
                }
                None if n > 0 => {
                    self.short.insert(NO_RATE);
                }
                None => {}
            }
        }
        if long > 0 && r.long.is_none() {
            self.short.insert(NO_RATE);
        }
    }

    pub fn merge(&mut self, o: &Cost) {
        self.usd += o.usd;
        self.priced = self.priced.saturating_add(o.priced);
        self.short.extend(o.short.iter().copied());
        self.unknown_models.extend(o.unknown_models.iter().cloned());
        self.off_list = self.off_list.saturating_add(o.off_list);
        self.off_list_why.extend(o.off_list_why.iter().cloned());
    }

    /// Whether every token of it has a list price.
    pub fn is_whole(&self) -> bool {
        self.short.is_empty() && self.off_list == 0
    }

    /// The figure as it is shown. `partial` says that counts are missing from the sum.
    pub fn words(&self, partial: bool) -> String {
        let whole = !partial && self.is_whole();
        if whole {
            return dollars(self.usd);
        }
        // Cut, not rounded: "at least" stays true. Under a cent there is no figure to give.
        let cut = (self.usd * 100.0).floor() / 100.0;
        if cut > 0.0 {
            format!("at least {}", dollars(cut))
        } else {
            "price unknown".into()
        }
    }
}

fn dollars(usd: f64) -> String {
    if usd > 0.0 && usd < 0.005 {
        return "<$0.01".into();
    }
    if usd < 100.0 {
        return format!("${usd:.2}");
    }
    let whole = format!("{:.0}", usd.floor());
    let mut out = String::new();
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    format!("${out}")
}

#[cfg(test)]
#[path = "prices/tests.rs"]
mod tests;
