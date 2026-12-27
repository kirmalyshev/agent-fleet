//! `agent-fleet pr`: a pull request, or a comment on one, on a forge the fleet writes to.

use std::io::{IsTerminal, Read};
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::cli::ctx::Ctx;
use crate::{Cmd, PrCmd};

/// The text of `file`, of stdin for `-` or none.
fn text(file: Option<&Path>) -> Result<String> {
    let text = match file.filter(|f| *f != Path::new("-")) {
        Some(file) => std::fs::read_to_string(file)
            .with_context(|| format!("cannot read {}", file.display()))?,
        None => {
            let mut stdin = std::io::stdin();
            if stdin.is_terminal() {
                bail!("no text: give --body-file <file>, or the text on stdin");
            }
            let mut text = String::new();
            stdin.read_to_string(&mut text)?;
            text
        }
    };
    Ok(text.trim_end().to_string())
}

/// `text` with the writer's name under it: all of the fleet writes with one account.
fn signed(text: &str, agent: &str) -> String {
    let name = agent.rsplit('/').next().unwrap_or(agent);
    format!("{text}\n\n— {name}")
}

/// The branch and the commit of the worktree this runs in.
fn standing() -> Result<(String, String)> {
    let here = std::env::current_dir()?;
    let branch = crate::worktree::git(&here, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .context("this is on no branch: run it in the worktree of the branch")?;
    let head = crate::worktree::git(&here, &["rev-parse", "--verify", "HEAD"])
        .context("this branch has no commit yet")?;
    Ok((branch, head))
}

pub(crate) async fn pr(ctx: &Ctx) -> Result<()> {
    let Cmd::Pr { cmd } = &ctx.cli.cmd else {
        unreachable!("dispatched by the command")
    };
    match cmd {
        PrCmd::Open {
            repo,
            title,
            body_file,
            base,
        } => {
            let server = crate::forge::writes_to(repo, "gh pr create")?;
            if title.trim().is_empty() {
                bail!("--title is empty");
            }
            let body = body_file.as_deref().map(|f| text(Some(f))).transpose()?;
            let (branch, head) = standing()?;
            let open = server
                .open(&branch, &head, title, body.as_deref(), base.as_deref())
                .await?;
            let name = crate::forge::pr_name(repo, open.number);
            match open.existed {
                true => println!("already open: {name} {} (into {})", open.url, open.target),
                false => println!("opened: {name} {} (into {})", open.url, open.target),
            }
        }
        PrCmd::Comment {
            repo,
            number,
            body_file,
        } => {
            let server =
                crate::forge::writes_to(repo, &format!("gh pr comment {number} -R {repo}"))?;
            let text = text(body_file.as_deref())?;
            if text.is_empty() {
                bail!("the comment is empty");
            }
            let me = ctx.pane_pinned_me().await?;
            let url = server.comment(*number, &signed(&text, &me.id)).await?;
            println!("commented: {url}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_comment_carries_the_agents_name_and_no_host() {
        assert_eq!(
            super::signed("fine", "agent:somehost/session/w-1"),
            "fine\n\n— w-1"
        );
    }
}
