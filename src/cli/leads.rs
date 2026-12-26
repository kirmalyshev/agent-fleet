//! `leads`: print what `lead_advice` reads from the hub's state, and for `--for` an issue's text
//! through `gh`.

use crate::fleet_config::LeadLimits;
use crate::*;

/// The `(repository, number)` `work` names, when it is an issue: `owner/name#12`, or a number
/// with `repo` given. Anything else is words.
pub(crate) fn issue<'a>(work: &'a str, repo: Option<&'a str>) -> Option<(&'a str, u64)> {
    let (repo, n) = match work.split_once('#') {
        Some((r, n)) if r.contains('/') && !r.contains(' ') => (r, n),
        _ => (repo?, work.strip_prefix('#').unwrap_or(work)),
    };
    Some((repo, n.parse().ok()?))
}

pub(crate) async fn run(
    ctx: &crate::cli::ctx::Ctx,
    repo: Option<&str>,
    work: Option<&str>,
) -> Result<()> {
    let limits = match fleet_config::machine_dir(&ctx.cli.instance) {
        Some(dir) => fleet_config::lead_limits(&dir)?,
        None => Default::default(),
    };
    let limits = |r: Option<&str>| {
        r.and_then(|r| limits.iter().find(|(k, _)| k.eq_ignore_ascii_case(r)))
            .map_or_else(LeadLimits::default, |(_, l)| *l)
    };
    let state = ctx.client()?.state().await?;
    let now = chrono::Utc::now();
    // `owner/name#12` narrows the leads to its repository only with `--repo`: a lead with no
    // tree there yet may still be the one.
    let leads = lead_advice::leads(&state, repo, &limits, now);
    let Some(work) = work else {
        print!("{}", lead_advice::render(&leads, now));
        return Ok(());
    };
    let text = match issue(work, repo) {
        Some((r, n)) => {
            let n = n.to_string();
            let args = ["issue", "view", &n, "--repo", r, "--json", "title,body"];
            let out = forge::github::text(&forge::github::bin(), &args).await?;
            let v: serde_json::Value = serde_json::from_str(&out).context("read gh's answer")?;
            format!(
                "{}\n{}",
                v["title"].as_str().unwrap_or_default(),
                v["body"].as_str().unwrap_or_default()
            )
        }
        None => work.to_string(),
    };
    let found = lead_advice::for_work(&state, &leads, repo, &text);
    print!("{}", lead_advice::render_for(&found, &leads));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_issue_is_named_by_repo_and_number_and_words_are_words() {
        assert_eq!(issue("o/r#12", None), Some(("o/r", 12)));
        assert_eq!(issue("12", Some("o/r")), Some(("o/r", 12)));
        assert_eq!(issue("#12", Some("o/r")), Some(("o/r", 12)));
        assert_eq!(issue("12", None), None);
        assert_eq!(issue("fix the sweep of o/r#12", None), None);
    }
}
