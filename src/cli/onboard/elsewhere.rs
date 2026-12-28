//! What `setup` asks and says of a project that is not on GitHub (#2141): where it is kept, and
//! at the end what still stands between the fleet and its server.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};

use super::{Answers, Line, named, note};
use crate::cmdline::sh_quote;
use crate::forge::{self, Reach, connect};
use crate::{fleet_config, setup};

/// Where the project is kept, as far as this run knows.
#[derive(Default)]
pub(super) struct Kept {
    pub no_forge: bool,
    pub server: Option<setup::OnServer>,
    pub open: Option<Open>,
}

/// What is still to be said by whoever cannot be asked in place.
pub(super) struct Open {
    /// Named already, when only the address is missing.
    pub(super) kind: Option<String>,
    pub(super) offered: Option<String>,
}

impl Open {
    pub(super) fn said(&self) -> String {
        let address = self
            .offered
            .as_deref()
            .unwrap_or("https://<server>/<project>");
        let looks = match &self.offered {
            Some(url) => format!("From its origin it looks like\n    {url}"),
            None => format!("It reads like\n    {address}"),
        };
        match &self.kind {
            // The command keeps the `--forge` that was typed, and takes it once.
            Some(_) => format!(
                "  Your project's address on its server. {looks}\n\
                 \x20                                             add: --url <address>"
            ),
            None => format!(
                "  Where is the project kept? It is not on GitHub. Say gitlab, onedev, or none\n\
                 \x20   (only a git repository: agents push their work, and it is merged by hand\n\
                 \x20   with git).\n\
                 \x20                                             add: --forge none\n\
                 \x20   For gitlab or onedev, also its address there. {looks}\n\
                 \x20                                             add: --forge <gitlab or onedev> --url <address>"
            ),
        }
    }
}

/// A line typed at the terminal; an input that has ended is no answer to ask for again.
fn typed(prompt: &str) -> Result<String> {
    print!("{prompt} ");
    std::io::stdout().flush()?;
    let mut said = String::new();
    if std::io::stdin().read_line(&mut said)? == 0 {
        bail!("the input ended: run `agent-fleet setup` again, or give --forge and --url");
    }
    Ok(said.trim().to_string())
}

fn asked_kind() -> Result<String> {
    println!(
        "This project is not on GitHub. Where is it kept? gitlab, onedev, or none if it is\n\
         only a git repository: then agents push their work, and it is merged by hand with git."
    );
    loop {
        let said = typed("Type one of the three:")?.to_ascii_lowercase();
        if matches!(said.as_str(), "gitlab" | "onedev" | "none") {
            return Ok(said);
        }
    }
}

/// An address the fleet can use, asked until one is given.
fn asked_url(dir: &Path, offered: Option<&str>) -> Result<String> {
    let prompt = match offered {
        Some(url) => format!("Its address on that server [{url}]:"),
        None => "Its address on that server, like https://<server>/<project>:".into(),
    };
    loop {
        let said = typed(&prompt)?;
        let url = match said.is_empty() {
            true => offered.unwrap_or_default().to_string(),
            false => said,
        };
        if url.is_empty() {
            continue;
        }
        match connect::token_file(dir, &url) {
            Ok(_) => return Ok(url),
            Err(e) => println!("{e:#}"),
        }
    }
}

pub(super) fn kept(
    dir: &Path,
    answers: &Answers,
    repo: Option<&(String, PathBuf)>,
    person: bool,
) -> Result<Kept> {
    let mut kept = Kept {
        no_forge: answers.no_forge,
        ..Kept::default()
    };
    let Some((slug, checkout)) = repo else {
        return Ok(kept);
    };
    let mut kind = answers.forge.clone();
    if kind.is_none() && !answers.no_forge && setup::unknown_forge(dir, slug, checkout) {
        match person {
            true => kind = Some(asked_kind()?),
            false => {
                kept.open = Some(Open {
                    kind: None,
                    offered: offered(checkout),
                })
            }
        }
    }
    match kind {
        Some(kind) if kind == "none" => kept.no_forge = true,
        Some(kind) => {
            let url = match &answers.url {
                Some(url) => {
                    connect::token_file(dir, url).context("--url")?;
                    Some(url.clone())
                }
                None if person => Some(asked_url(dir, offered(checkout).as_deref())?),
                None => None,
            };
            match url {
                Some(url) => {
                    kept.server = Some(setup::OnServer {
                        kind,
                        url,
                        required_jobs: answers.required_jobs.clone(),
                    })
                }
                None => {
                    kept.open = Some(Open {
                        kind: Some(kind),
                        offered: offered(checkout),
                    })
                }
            }
        }
        None => {}
    }
    Ok(kept)
}

fn offered(checkout: &Path) -> Option<String> {
    forge::origin(checkout).and_then(|o| connect::offered_url(&o))
}

/// `text` in lines of at most 100 columns, four of them the indent of a `!` line's own words.
fn wrapped(text: &str) -> String {
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let last = lines.len() - 1;
        let line = &mut lines[last];
        if line.is_empty() {
            line.push_str(word);
        } else if line.chars().count() + 1 + word.chars().count() <= 96 {
            line.push(' ');
            line.push_str(word);
        } else {
            lines.push(word.to_string());
        }
    }
    lines.join("\n    ")
}

/// The `!` lines of the end of a run while `slug`'s server cannot be worked with, or merges
/// nothing yet. The run is a good one all the same.
pub(super) async fn server_lines(dir: &Path, slug: &str) -> Result<Vec<Line>> {
    let Some(entry) = setup::server_entry(dir, slug)? else {
        return Ok(Vec::new());
    };
    let Some(url) = entry.url.clone() else {
        return Ok(Vec::new());
    };
    let parsed = reqwest::Url::parse(&url).ok();
    let host = parsed
        .as_ref()
        .and_then(|u| Some((u.host_str()?, u.port())))
        .map_or_else(
            || url.clone(),
            |(host, port)| match port {
                Some(port) => format!("{host}:{port}"),
                None => host.to_string(),
            },
        );
    let requests = match entry.kind == "gitlab" {
        true => "merge requests",
        false => "pull requests",
    };
    let paste = |command: String| {
        format!(
            "    In your own terminal, not in an agent's chat: paste this line, press Enter, \
             paste the token,\n    press Enter. Nothing shows while you paste.\n\n    \
             {command}\n\n    {}",
            wrapped(&format!("{}.", connect::rights(&entry.kind)))
        )
    };
    let mut out = Vec::new();
    let server = match forge::reach(&entry).await {
        Reach::Answers => None,
        Reach::NoToken(file) => Some(format!(
            "The fleet has no token for {host} yet. Agents work, but until it has one they\n    \
             cannot open or review {requests} there, and nothing is merged.\n{}",
            paste(connect::token_command(&file))
        )),
        Reach::Refused(file) => Some(format!(
            "{host} does not accept the token in {}. Make a new one there.\n{}",
            file.display(),
            paste(connect::new_token_command(&file))
        )),
        Reach::Silent => Some(format!(
            "{host} did not answer. Agents work; reviews and merges wait until it does. \
             `agent-fleet doctor` asks again."
        )),
        Reach::Other(why) => Some(why),
    };
    out.extend(server.map(note));
    if entry.required_jobs.as_ref().is_some_and(|j| !j.is_empty()) {
        return Ok(out);
    }
    let Some(checkout) = fleet_config::registered(dir)?.remove(slug) else {
        return Ok(out);
    };
    let stand = match entry.kind == "gitlab" {
        true => "On GitLab they stand on the page of a pipeline, under Jobs.",
        false => "On OneDev they stand on the project's Builds page, in the Build column.",
    };
    // Named by itself: a command at the start of a line gets no `--instance` from the render.
    let program = named(": agent-fleet ");
    let program = program.trim_start_matches(": ");
    let why = wrapped(&format!(
        "Your fleet does not merge in this project yet: it has not been told which checks must \
         be green first. {stand} When you know their names:"
    ));
    out.push(note(format!(
        "{why}\n      {program}repo add {} {} --forge {} --url {} --required-job <name>",
        sh_quote(slug),
        sh_quote(&checkout.to_string_lossy()),
        entry.kind,
        sh_quote(&url)
    )));
    Ok(out)
}
