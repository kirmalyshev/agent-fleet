//! OpenRouter.

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::Provider;
use crate::event::{AgentQuota, QuotaWindow};

pub(super) const PROVIDER: Provider = Provider {
    site: "https://openrouter.ai",
    balance: "/api/v1/key",
    read,
};

/// What `GET /api/v1/key` says the key may still spend, as the quota row of account `kind`.
/// A key with a cap has one window, `credit`; one without says `no limit set`. 402 is an account
/// with no credit. Anything else is no reading. Only the two numbers are taken from the answer:
/// its `label` shows part of the key.
fn read(
    host: &str,
    kind: &str,
    status: u16,
    body: &str,
    read_at: DateTime<Utc>,
) -> Option<AgentQuota> {
    let row = |windows, plan: String, exhausted| AgentQuota {
        host: host.into(),
        kind: kind.into(),
        windows,
        plan: Some(plan),
        exhausted,
        read_at,
    };
    if status == 402 {
        return Some(row(Vec::new(), "no credit".into(), true));
    }
    if status != 200 {
        return None;
    }
    let v: Value = serde_json::from_str(body).ok()?;
    let limit = v["data"].get("limit")?;
    if limit.is_null() {
        return Some(row(Vec::new(), "no limit set".into(), false));
    }
    let limit = limit.as_f64()?;
    let left = v["data"]["limit_remaining"].as_f64()?.max(0.0);
    let used_pct = if limit > 0.0 {
        (100.0 * (limit - left) / limit).clamp(0.0, 100.0)
    } else {
        100.0
    };
    let window = QuotaWindow {
        name: "credit".into(),
        used_pct,
        resets_at: None,
    };
    Some(row(vec![window], format!("${left:.2} left"), left <= 0.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_key_answer_reads_as_money_left_no_limit_or_no_credit() {
        let at = Utc::now();
        let read = |status, body: &str| super::read("h", "key@~/k", status, body, at);
        let capped = |limit: f64, left: f64| {
            let body = json!({ "data": { "label": "sk-or-v1-inv...ted", "limit": limit,
                "limit_remaining": left } });
            read(200, &body.to_string()).unwrap()
        };
        let q = capped(20.0, 5.0);
        assert_eq!(
            (q.plan.as_deref(), q.exhausted),
            (Some("$5.00 left"), false)
        );
        assert_eq!(
            (q.windows[0].name.as_str(), q.windows[0].used_pct),
            ("credit", 75.0)
        );
        for q in [capped(20.0, 0.0), capped(20.0, -1.0), capped(0.0, 0.0)] {
            assert_eq!(q.windows[0].used_pct, 100.0);
            assert!(q.exhausted);
        }
        let q = read(200, r#"{"data":{"limit":null,"limit_remaining":null}}"#).unwrap();
        assert_eq!(
            (q.plan.as_deref(), q.exhausted),
            (Some("no limit set"), false)
        );
        assert!(q.windows.is_empty());
        assert!(read(402, "").unwrap().exhausted);
        for (status, body) in [(401, "{}"), (500, ""), (200, "{}"), (200, "<html>")] {
            assert_eq!(read(status, body), None, "{status} {body}");
        }
    }
}
