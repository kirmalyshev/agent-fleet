//! `assess`: what `assess` reads from the hub's records, or from a log file, and an issue's title
//! through `gh`; what a spawn shows and keeps of it.

use std::path::PathBuf;
use std::time::Duration;

use crate::*;

/// What the command line asks. A struct of its own: every field written into `Cmd` adds to the
/// stack clap's one function for it takes.
#[derive(clap::Args)]
pub(crate) struct Args {
    /// An issue: `owner/name#12`, or `12` with `--repo`.
    #[arg(required_unless_present_any = ["title", "score", "correct"])]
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
    /// Give a task the kind it is, `task:<name>/<n>` or `owner/name#12`; the last one counts.
    #[arg(long, value_name = "TASK", requires = "kind",
          conflicts_with_all = ["issue", "title", "score", "db", "repo", "json"])]
    pub correct: Option<String>,
    #[arg(long, requires = "correct", value_parser = crate::assess::KINDS)]
    pub kind: Option<String>,
}

/// The advice a spawn shows: `None` where the hub gives no record within a second, and the spawn
/// waits no longer.
pub(crate) async fn at_spawn(
    ctx: &crate::cli::ctx::Ctx,
    repo: &str,
    title: &str,
    issue: Option<u64>,
) -> Option<assess::Advice> {
    let read = async { ctx.client()?.assess(Some(repo)).await };
    let records = tokio::time::timeout(Duration::from_secs(1), read)
        .await
        .ok()?
        .ok()?;
    Some(assess::advise(
        &assess::Rules::shipped(),
        &records,
        title,
        repo,
        issue,
    ))
}

/// `--correct`: the kind alone, on a task the hub knows.
async fn correct(ctx: &crate::cli::ctx::Ctx, what: &str, kind: Option<String>) -> Result<()> {
    let task = match cli::leads::issue(what, None) {
        Some((repo, n)) => state::task_id(repo, n),
        None => what.to_string(),
    };
    let state = ctx.client()?.state().await?;
    let project = &state
        .tasks
        .get(&task)
        .with_context(|| format!("no task {task}"))?
        .project;
    let body = Known::TaskAssessed(event::TaskAssessed {
        kind,
        ..Default::default()
    });
    let e = Envelope::new(ctx.me().await?, project, body).task(&task);
    ctx.write(e).await?;
    Ok(())
}

pub(crate) async fn run(ctx: &crate::cli::ctx::Ctx, asked: &Args) -> Result<()> {
    if let Some(what) = &asked.correct {
        return correct(ctx, what, asked.kind.clone()).await;
    }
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
        let out = gh::text(&gh::bin(), &args).await?;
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
