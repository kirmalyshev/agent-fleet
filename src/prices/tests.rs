use super::*;
use crate::state::{Above as Big, Billing, OffList};

const M: u64 = 1_000_000;

fn count(model: &str, billing: Option<Billing>) -> TokenCount {
    TokenCount {
        model: model.into(),
        effort: None,
        input: Some(M),
        cache_write: Some(M),
        cache_read: Some(M),
        output: Some(M),
        billing,
    }
}

/// A writer's word that all cache writes were long.
fn said() -> Billing {
    Billing {
        cache_write_long: Some(M),
        ..Default::default()
    }
}

fn cost(table: &Table, counts: &[TokenCount]) -> Cost {
    let mut cost = Cost::default();
    counts.iter().for_each(|c| cost.add(c, table));
    cost
}

fn words(counts: &[TokenCount]) -> String {
    cost(&Table::load(None).unwrap(), counts).words(false)
}

#[test]
fn a_known_model_is_priced_with_each_lifetime_at_its_rate() {
    // 4 input + 8 long write + 0.2 read + 20 output.
    assert_eq!(words(&[count("claude-opus-5-6", Some(said()))]), "$32.20");
    let short = Billing {
        cache_write_long: Some(0),
        ..Default::default()
    };
    assert_eq!(words(&[count("claude-opus-5-6", Some(short))]), "$29.20");
}

#[test]
fn what_has_no_price_is_never_zero() {
    let table = Table::load(None).unwrap();
    assert_eq!(
        words(&[count("some-new-model", Some(said()))]),
        "price unknown"
    );
    assert_eq!(words(&[count("claude-opus-5-6", None)]), "price unknown");
    let mixed = cost(
        &table,
        &[
            count("claude-opus-5-6", Some(said())),
            count("some-new-model", Some(said())),
        ],
    );
    assert_eq!(mixed.words(false), "at least $32.20");
    assert_eq!(
        mixed.unknown_models.into_iter().collect::<Vec<_>>(),
        ["some-new-model"]
    );
    // Counts that are missing from the sum make a whole price a lower one.
    let whole = cost(&table, &[count("claude-opus-5-6", Some(said()))]);
    assert_eq!(whole.words(true), "at least $32.20");
}

#[test]
fn a_part_of_less_than_a_cent_is_not_said_as_zero() {
    let mut small = count("claude-opus-5-6", Some(Billing::default()));
    (small.input, small.cache_write, small.cache_read) = (Some(0), Some(0), Some(0));
    small.output = Some(100);
    let table = Table::load(None).unwrap();
    let cost = cost(&table, &[small]);
    assert_eq!(cost.words(true), "price unknown");
    assert_eq!(cost.words(false), "<$0.01");
}

#[test]
fn an_unknown_count_is_not_priced_as_none() {
    let mut c = count("claude-opus-5-6", Some(said()));
    c.output = None;
    assert_eq!(words(&[c]), "at least $12.20");
    // A cache write of a lifetime nobody told is taken at the shorter rate.
    let c = count("claude-opus-5-6", Some(Billing::default()));
    assert_eq!(words(&[c]), "at least $29.20");
}

#[test]
fn a_part_off_the_list_is_left_out_and_said() {
    let billing = Billing {
        off_list: vec![OffList {
            why: "fast".into(),
            output: Some(M / 2),
            ..Default::default()
        }],
        ..said()
    };
    let table = Table::load(None).unwrap();
    let cost = cost(&table, &[count("claude-opus-5-6", Some(billing))]);
    assert_eq!(cost.words(false), "at least $22.20");
    assert_eq!(cost.off_list, M / 2);
    assert_eq!(cost.off_list_why.into_iter().collect::<Vec<_>>(), ["fast"]);
}

#[test]
fn the_part_above_a_size_has_that_sizes_rates_and_only_that_size() {
    let above = |prompt_over, output| Billing {
        above: vec![Big {
            prompt_over,
            output: Some(output),
            ..Default::default()
        }],
        ..said()
    };
    let haiku = |b| count("claude-haiku-5-5", Some(b));
    // 0.1 + 0.2 + 0.01 and no output above; then all of the output above, at 2.5.
    assert_eq!(words(&[haiku(above(100_000, 0))]), "$0.81");
    assert_eq!(words(&[haiku(above(100_000, M))]), "$2.81");
    // Counted by another size: what was above ours is not known.
    assert_eq!(words(&[haiku(above(200_000, 0))]), "at least $0.81");
    assert_eq!(words(&[haiku(said())]), "at least $0.81");
}

#[test]
fn a_machines_row_replaces_the_tables() {
    let own: toml::Value = toml::from_str(
        r#"[claude-opus-5-6]
           input = 1.0
           cache_write_long = 1.0
           cache_read = 1.0
           output = 1.0"#,
    )
    .unwrap();
    let table = Table::load(Some(own)).unwrap();
    let cost = cost(&table, &[count("claude-opus-5-6", Some(said()))]);
    assert_eq!(cost.words(false), "$4.00");
    assert!(table.own.contains("claude-opus-5-6"));
    let typo: toml::Value = toml::from_str("[m]\ninput = 1\noutput = 1\nreed = 1").unwrap();
    assert!(Table::load(Some(typo)).is_err());
}

#[test]
fn every_row_of_the_table_is_dated_and_its_longer_write_costs_more() {
    let table = Table::load(None).unwrap();
    assert_eq!(table.read.len(), 10);
    for (model, row) in &table.rows {
        if let (Some(short), Some(long)) = (row.cache_write, row.cache_write_long) {
            assert!(long > short, "{model}");
        }
        if let Some(a) = &row.above {
            assert!(a.input > row.input && a.output > row.output, "{model}");
        }
    }
    assert_eq!(dollars(1_120.9), "$1,120");
    assert_eq!(dollars(0.001), "<$0.01");
}
