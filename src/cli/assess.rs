//! `assess`: what `assess` reads from the hub's records, or from a log file, and an issue's title
//! through `gh`.

use std::path::PathBuf;

use crate::*;

/// What the command line asks. A struct of its own: every field written into `Cmd` adds to the
/// stack clap's one function for it takes.
#[derive(clap::Args)]
pub(crate) struct Args {
    /// An issue: `owner/name#12`, or `12` with `--repo`.
    #[arg(required_unless_present_any = ["title", "score"])]
    pub issue: Option<String>,
    /// What is to be done, in words, instead of an issue.
    #[arg(long, requires = "repo", conflicts_with = "issue")]
    pub title: Option<String>,
    /// The repository, `owner/name`.
    #[arg(long)]
    pub repo: Option<String>,
    /// How good the advice is over the newest third of the finished tasks, each judged only by
    /// what had ended before it began.
    #[arg(long, conflicts_with_all = ["issue", "title", "repo"])]
    pub score: bool,
    /// With `--score`, a sorted sample to set the kinds against: one `<task id> <kind>` a line.
    #[arg(long, requires = "score")]
    pub truth: Option<PathBuf>,
    /// Read this event log instead of asking the hub.
    #[arg(long)]
    pub db: Option<PathBuf>,
    #[arg(long)]
    pub json: bool,
}

pub(crate) async fn run(ctx: &crate::cli::ctx::Ctx, asked: &Args) -> Result<()> {
    let rules = assess::Rules::shipped();
    // The repository and, of an issue, its number and title.
    let task = if asked.score {
        None
    } else if let Some(title) = &asked.title {
        let repo = asked.repo.as_deref().context("--title needs --repo")?;
        Some((repo.to_string(), None, title.to_string()))
    } else {
        let what = asked.issue.as_deref().unwrap_or_default();
        let (repo, n) = cli::leads::issue(what, asked.repo.as_deref())
            .with_context(|| format!("\"{what}\" is no issue: owner/name#12, or 12 with --repo"))?;
        let number = n.to_string();
        let args = ["issue", "view", &number, "--repo", repo, "--json", "title"];
        let out = forge::github::text(&forge::github::bin(), &args).await?;
        let v: serde_json::Value = serde_json::from_str(&out).context("read gh's answer")?;
        let title = v["title"].as_str().context("gh gave no title")?;
        Some((repo.to_string(), Some(n), title.to_string()))
    };
    let records = match &asked.db {
        Some(db) => assess::records(&store::Store::open_readonly(db)?.all()?),
        None => {
            let repo = task.as_ref().map(|(repo, ..)| repo.as_str());
            ctx.client()?.assess(repo).await?
        }
    };
    let out = match task {
        None => {
            let sorted = asked
                .truth
                .as_deref()
                .map(assess::read_sorted)
                .transpose()?;
            let newest = records.len() / 3;
            let s = assess::score(&rules, &records, newest, &sorted.unwrap_or_default());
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
