//! `assess`: what `assess` reads from the hub's records, or from a log file, and an issue's title
//! through `gh`.

use std::path::Path;

use crate::*;

/// What the command line asks.
pub(crate) struct Asked<'a> {
    pub issue: Option<&'a str>,
    pub title: Option<&'a str>,
    pub repo: Option<&'a str>,
    pub score: bool,
    pub db: Option<&'a Path>,
    pub json: bool,
}

pub(crate) async fn run(ctx: &crate::cli::ctx::Ctx, asked: Asked<'_>) -> Result<()> {
    let rules = assess::Rules::shipped();
    // The repository and, of an issue, its number and title.
    let task = if asked.score {
        None
    } else if let Some(title) = asked.title {
        let repo = asked.repo.context("--title needs --repo")?;
        Some((repo.to_string(), None, title.to_string()))
    } else {
        let what = asked.issue.unwrap_or_default();
        let (repo, n) = cli::leads::issue(what, asked.repo)
            .with_context(|| format!("\"{what}\" is no issue: owner/name#12, or 12 with --repo"))?;
        let number = n.to_string();
        let args = ["issue", "view", &number, "--repo", repo, "--json", "title"];
        let out = forge::github::text(&forge::github::bin(), &args).await?;
        let v: serde_json::Value = serde_json::from_str(&out).context("read gh's answer")?;
        let title = v["title"].as_str().context("gh gave no title")?;
        Some((repo.to_string(), Some(n), title.to_string()))
    };
    let records = match asked.db {
        Some(db) => assess::records(&store::Store::open_readonly(db)?.all()?),
        None => {
            let repo = task.as_ref().map(|(repo, ..)| repo.as_str());
            ctx.client()?.assess(repo).await?
        }
    };
    let out = match task {
        None => {
            let s = assess::score(&rules, &records, records.len() / 3);
            match asked.json {
                true => serde_json::to_string_pretty(&s)? + "\n",
                false => assess::render_score(&s),
            }
        }
        Some((repo, issue, title)) => {
            let a = assess::advise(&rules, &records, &title, &repo, issue);
            match asked.json {
                true => serde_json::to_string_pretty(&a)? + "\n",
                false => assess::render(&a),
            }
        }
    };
    print!("{out}");
    Ok(())
}
