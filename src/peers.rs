//! What two hubs share for tells between them (#2570): the files that set a link up, the kinds
//! that may cross it and the frames on it. The link itself is `hub/peers.rs`. Each operator
//! sets their own side up (`agent-fleet mint-token peer:<name>`, `agent-fleet peer add`);
//! nothing opens a link by itself. No older hub reads either file.

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::event::TellKind;

/// Beside the hub's token table: the `peer:<name> <token>` lines of the hubs that may dial this
/// one.
pub(crate) const TOKENS: &str = "peer-tokens";
/// Beside it: the `<name> <url> <token> <hours>` lines of the hubs this one dials.
pub(crate) const DIALED: &str = "peers";

/// Hours without an answer after which the sender is told, unless `peer add` says otherwise.
pub(crate) const REMIND_HOURS: u32 = 4;

/// The longest text a tell carries across.
pub(crate) const MAX_TEXT: usize = 16 * 1024;
/// The largest frame: a text, escaped, and its few names.
pub(crate) const MAX_FRAME: usize = 128 * 1024;

/// The kinds that may cross: words. Every kind that carries authority on a hub (the merge brake,
/// a lead's `GO` or verdict, a handoff) stays at home, as do the fleet's own.
pub(crate) fn crosses(kind: &str) -> bool {
    matches!(
        TellKind::parse(kind),
        TellKind::Ask
            | TellKind::Question
            | TellKind::Answer
            | TellKind::Ack
            | TellKind::Info
            | TellKind::Fyi
            | TellKind::Blocked
            | TellKind::Done
    )
}

/// What `crosses` allows, for a refusal to say.
pub(crate) const CROSSING: &str = "ASK QUESTION ANSWER ACK INFO FYI BLOCKED DONE";

/// A peer's name: what stands in `peer:<name>/…` and on a line of the files.
pub(crate) fn check_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 40
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)),
        "a peer's name is up to 40 letters, digits, `-`, `_` or `.`: {name:?}"
    );
    Ok(())
}

/// One frame on the link. `req` pairs a request with its `Reply`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case")]
pub(crate) enum Frame {
    Tell {
        req: u64,
        tell: Carried,
    },
    Receipt {
        req: u64,
        id: String,
        what: Receipt,
    },
    Reply {
        req: u64,
        /// Why it was refused; none: done.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refused: Option<String>,
    },
}

/// A tell as it crosses: words and names, never an event. The far hub builds its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Carried {
    /// The id of the `msg.sent`, the same in both logs.
    pub id: String,
    /// The sender's short name on its hub.
    pub from: String,
    /// The addressee's short name on the far hub, or `coordinator`.
    pub to: String,
    pub kind: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub text: String,
    /// The tell it answers, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<String>,
}

/// How far the far side says a tell got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Receipt {
    Delivered,
    Read,
    Failed,
}

/// A hub this one dials.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Dialed {
    pub name: String,
    pub url: String,
    pub token: String,
    pub remind_hours: u32,
}

/// The lines of `file` that say something; no file says nothing.
fn lines(file: &Path) -> Result<Vec<String>> {
    match std::fs::read_to_string(file) {
        Ok(t) => Ok(t
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_string)
            .collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).with_context(|| format!("read {}", file.display())),
    }
}

/// The hubs `file` says to dial. A bad line is named by number, never shown: it holds a token.
pub(crate) fn dialed(file: &Path) -> Result<Vec<Dialed>> {
    let mut out = Vec::new();
    for (n, line) in lines(file)?.iter().enumerate() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let entry = match words.as_slice() {
            [name, url, token, hours] => hours.parse().ok().map(|remind_hours| Dialed {
                name: (*name).into(),
                url: (*url).into(),
                token: (*token).into(),
                remind_hours,
            }),
            _ => None,
        };
        let Some(entry) = entry else {
            bail!(
                "{}: entry {}: expected `<name> <url> <token> <hours>`",
                file.display(),
                n + 1
            );
        };
        out.push(entry);
    }
    Ok(out)
}

/// Refuses a token for a hub that is dialed already: each way's link would take the other's
/// place for ever.
pub(crate) fn may_let_in(dir: &Path, name: &str) -> Result<()> {
    ensure!(
        !dialed(&dir.join(DIALED))?.iter().any(|d| d.name == name),
        "hub {name} is already dialed; one direction carries both: `agent-fleet peer rm {name}` first"
    );
    Ok(())
}

/// Lets `name` in with `token` and with no older one: a new token is how one is taken back.
pub(crate) fn let_in(dir: &Path, name: &str, token: &str) -> Result<()> {
    let scope = format!("peer:{name}");
    let mut kept = lines(&dir.join(TOKENS))?;
    kept.retain(|l| l.split_whitespace().next() != Some(&scope));
    kept.push(format!("{scope} {token}"));
    write(dir, TOKENS, &kept)
}

/// Each `peer:<name> <token>` line of `file`, as name and token.
pub(crate) fn tokens(file: &Path) -> Result<Vec<(String, String)>> {
    let of = |line: &String| {
        let (scope, token) = line.split_once(' ')?;
        let name = scope.strip_prefix("peer:")?;
        Some((name.to_string(), token.trim().to_string()))
    };
    Ok(lines(file)?.iter().filter_map(of).collect())
}

/// One side of a link as the hub knows it now: `GET /peers`, for `peer ls`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct LinkState {
    pub name: String,
    /// This hub dials that one; else that one dials in.
    pub dials: bool,
    pub up: bool,
    /// Since when it is up or down; absent for one not up since the hub started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<chrono::DateTime<chrono::Utc>>,
}

/// The name of the peer `presented` is the token of, as `file` says now.
pub(crate) fn accepted(
    file: &Path,
    presented: &str,
    same: fn(&[u8], &[u8]) -> bool,
) -> Option<String> {
    let mut found = None;
    for line in lines(file).ok()? {
        if let Some((scope, token)) = line.split_once(' ')
            && let Some(name) = scope.strip_prefix("peer:")
            && same(presented.as_bytes(), token.trim().as_bytes())
        {
            found = Some(name.to_string());
        }
    }
    found
}

fn write(dir: &Path, file: &str, lines: &[String]) -> Result<()> {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    crate::files::write_private(dir, file, text.as_bytes())?;
    Ok(())
}

/// `agent-fleet peer add`: the hub at `url` is dialed as `name`; an entry of that name is
/// replaced.
pub(crate) fn add(dir: &Path, new: &Dialed) -> Result<()> {
    check_name(&new.name)?;
    ensure!(
        new.url.starts_with("http://") || new.url.starts_with("https://"),
        "the url of a hub starts with http:// or https://"
    );
    ensure!(
        !new.url.contains(char::is_whitespace) && !new.token.contains(char::is_whitespace),
        "a url and a token hold no space"
    );
    ensure!(!new.token.is_empty(), "the token file is empty");
    ensure!(
        !tokens(&dir.join(TOKENS))?
            .iter()
            .any(|(n, _)| *n == new.name),
        "hub {0} already dials in; one direction carries both: `agent-fleet peer rm {0}` first",
        new.name
    );
    let file = dir.join(DIALED);
    let mut kept = lines(&file)?;
    kept.retain(|l| l.split_whitespace().next() != Some(&new.name));
    kept.push(format!(
        "{} {} {} {}",
        new.name, new.url, new.token, new.remind_hours
    ));
    write(dir, DIALED, &kept)
}

/// `agent-fleet peer rm`: `name` is neither dialed nor accepted any more. `false`: it was
/// neither.
pub(crate) fn remove(dir: &Path, name: &str) -> Result<bool> {
    let mut found = false;
    for (file, is) in [(DIALED, name.to_string()), (TOKENS, format!("peer:{name}"))] {
        let had = lines(&dir.join(file))?;
        let kept: Vec<String> = had
            .iter()
            .filter(|l| l.split_whitespace().next() != Some(&is))
            .cloned()
            .collect();
        if kept.len() != had.len() {
            write(dir, file, &kept)?;
            found = true;
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_words_cross() {
        for kind in CROSSING.split(' ') {
            assert!(crosses(kind), "{kind}");
        }
        for kind in [
            "GO",
            "CHANGES",
            "STOP",
            "HOLD",
            "REVIEW",
            "READY",
            "HANDOFF",
            "DECIDE",
            "APPROVED",
            "CARD",
            "UNBLOCKED",
            "SOMETHING",
        ] {
            assert!(!crosses(kind), "{kind}");
        }
    }

    #[test]
    fn a_peer_is_added_replaced_and_removed_on_both_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = Dialed {
            name: "b".into(),
            url: "http://127.0.0.1:1".into(),
            token: "t1".into(),
            remind_hours: 4,
        };
        add(dir.path(), &b).unwrap();
        b.token = "t2".into();
        add(dir.path(), &b).unwrap();
        assert_eq!(dialed(&dir.path().join(DIALED)).unwrap(), [b.clone()]);
        std::fs::write(dir.path().join(TOKENS), "peer:b tok\npeer:c other\n").unwrap();
        assert!(remove(dir.path(), "b").unwrap());
        assert!(dialed(&dir.path().join(DIALED)).unwrap().is_empty());
        let tokens = dir.path().join(TOKENS);
        assert_eq!(accepted(&tokens, "tok", |a, b| a == b), None);
        assert_eq!(accepted(&tokens, "other", |a, b| a == b), Some("c".into()));
        assert!(!remove(dir.path(), "b").unwrap());
        assert!(check_name("a b").is_err() && check_name("a/b").is_err());
    }
}
