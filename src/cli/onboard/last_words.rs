//! The hub or the host that `setup` typed into a pane and that stopped as it started: that it
//! did, what it said last, and what to do (#2773).

use std::net::{IpAddr, SocketAddr, TcpListener};
use std::time::Duration;

use serde_json::json;

use super::made::{MadePane, Proven, Role, read};
use super::stop::Halt;
use crate::mux::{Mux, herdr_call};

/// The lines of its error that are shown.
const LINES: usize = 8;

/// What the typed line of `role` holds, to find the output below it.
fn typed(role: Role) -> Option<&'static str> {
    match role {
        Role::Hub => Some("hub --listen"),
        Role::Host => Some("host --session"),
        Role::Coordinator => None,
    }
}

/// What the program of the pane `made` said as it stopped; empty where it said nothing. `None`
/// while that it stopped is not proven: it runs, it is only slow, or its line never ran.
/// `idle`: whether nothing runs in the pane.
pub(super) async fn of_pane(
    mux: &Mux,
    made: &MadePane,
    idle: impl Fn(&super::made::Now) -> bool,
) -> Option<Vec<String>> {
    let typed = typed(made.role)?;
    let mut said = None;
    // Twice, a moment apart: a pane used before still shows the last run's error until the new
    // line is on it.
    for again in [false, true] {
        if again {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        if made.program.is_some_and(Proven::alive) {
            return None;
        }
        let now = read(mux, &made.pane).await.ok()??;
        if !idle(&now) {
            return None;
        }
        let ask = json!({ "pane_id": made.pane, "source": "recent_unwrapped",
                          "strip_ansi": true });
        let screen = herdr_call(mux, "pane.read", ask).await.ok()?;
        said = error(screen["read"]["text"].as_str()?, typed);
        // A program that was seen and is gone stopped, whatever its pane shows.
        if said.is_none() && made.program.is_none() {
            return None;
        }
    }
    Some(said.unwrap_or_default())
}

/// The error below the last line of `screen` that holds `typed`.
fn error(screen: &str, typed: &str) -> Option<Vec<String>> {
    let mut lines = screen[screen.rfind(typed)?..]
        .lines()
        .skip(1)
        .skip_while(|l| !(l.starts_with("Error:") || l.contains("panicked at")));
    let first = lines.next()?;
    let mut out = vec![first];
    if first.starts_with("Error:") {
        // What anyhow writes below: the causes, indented. The shell's prompt is not.
        out.extend(lines.take_while(|l| {
            l.trim().is_empty() || l.starts_with([' ', '\t']) || l.starts_with("Caused by:")
        }));
    } else {
        out.extend(lines.next());
    }
    let out = out.into_iter().map(str::trim_end);
    Some(
        out.filter(|l| !l.is_empty())
            .take(LINES)
            .map(String::from)
            .collect(),
    )
}

/// `line` with nothing of the person or their network in it, and no key: the home folder, the
/// computer's name, every address but the loopback one, every long key-like word.
fn clean(line: &str, home: &str, host: &str) -> String {
    let mut line = line.to_string();
    if home.len() > 1 {
        line = names(&line, home, "~");
    }
    line = hosts_of_urls(&line);
    // A Mac's name has a dot (`box.local`): the whole of it first, then what is before the dot.
    if !host.is_empty() {
        line = names(&line, host, "<this computer>");
    }
    let short = host.split('.').next().unwrap_or_default();
    line = words(
        &line,
        |c| c.is_ascii_alphanumeric() || "-_".contains(c),
        |word| {
            if !short.is_empty() && word.eq_ignore_ascii_case(short) {
                return Some("<this computer>".into());
            }
            let key = word.len() >= 32 && word.chars().any(|c| c.is_ascii_digit());
            key.then(|| "<key>".into())
        },
    );
    words(
        &line,
        |c| c.is_ascii_hexdigit() || ".:[]%".contains(c),
        |word| {
            let bare = word.trim_end_matches(['.', ':']);
            let rest = &word[bare.len()..];
            let (ip, port) = match bare.parse::<SocketAddr>() {
                Ok(a) => (a.ip(), format!(":{}", a.port())),
                Err(_) => (
                    bare.trim_matches(['[', ']']).parse::<IpAddr>().ok()?,
                    String::new(),
                ),
            };
            (!ip.is_loopback()).then(|| format!("<address>{port}{rest}"))
        },
    )
}

/// `line` with `name` replaced by `new`, whatever its case, where the name ends there: a folder
/// `/home/jo` is not in `/home/john`.
fn names(line: &str, name: &str, new: &str) -> String {
    // ASCII only: every byte keeps its place.
    let (low, name) = (line.to_ascii_lowercase(), name.to_ascii_lowercase());
    let (mut out, mut done) = (String::new(), 0);
    for (at, found) in low.match_indices(&name) {
        let mut next = line[at + found.len()..].chars();
        let goes_on = match next.next() {
            Some('.') => next.next().is_some_and(char::is_alphanumeric),
            c => c.is_some_and(|c| c.is_alphanumeric() || "-_".contains(c)),
        };
        if !goes_on {
            out.push_str(&line[done..at]);
            out.push_str(new);
            done = at + found.len();
        }
    }
    out.push_str(&line[done..]);
    out
}

/// `line` with each run of `of` characters replaced where `new` says so.
fn words(line: &str, of: impl Fn(char) -> bool, new: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut word = String::new();
    for c in line.chars().map(Some).chain([None]) {
        match c {
            Some(c) if of(c) => word.push(c),
            _ => {
                out.push_str(&new(&word).unwrap_or_else(|| word.clone()));
                word.clear();
                out.extend(c);
            }
        }
    }
    out
}

/// A URL's host that is not this computer's own loopback is a name of the person's network.
fn hosts_of_urls(line: &str) -> String {
    let mut parts = line.split("://");
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let end = part.find(['/', ' ', ')', '"', '\'', '?']);
        let (at, rest) = part.split_at(end.unwrap_or(part.len()));
        let host = at.rsplit_once(':').map_or(at, |(h, _)| h);
        out.push_str("://");
        match ["127.0.0.1", "localhost", "[::1]"].contains(&host) {
            true => out.push_str(at),
            false => {
                out.push_str("<address>");
                out.push_str(&at[host.len()..]);
            }
        }
        out.push_str(rest);
    }
    out
}

/// This call with `port` for its port, and every other choice as it was given.
fn with_port(args: &[String], port: u16) -> Vec<String> {
    let mut out = Vec::new();
    let mut args = args.iter();
    while let Some(a) = args.next() {
        if a == "--port" {
            args.next();
        } else if !a.starts_with("--port=") {
            out.push(a.clone());
        }
    }
    out.extend(["--port".to_string(), port.to_string()]);
    out
}

/// What another port would need to be offered, and the commands to say.
pub(super) struct Again {
    /// This very call.
    pub(super) same: String,
    /// The call with its arguments, to write it with another port.
    pub(super) args: Vec<String>,
    pub(super) words: fn(&[String]) -> String,
    /// Another port would not move all of the fleet: a host runs, which stays on this one, or
    /// the hub's address was given outright.
    pub(super) port_stays: bool,
}

/// The stop for a port that another program holds.
pub(super) fn port_taken(what: String, port: u16, again: &Again) -> anyhow::Error {
    let next = format!("Another program on this computer uses port {port}.");
    let free = (port.saturating_add(1)..port.saturating_add(100))
        .find(|p| TcpListener::bind(("127.0.0.1", *p)).is_ok());
    match free.filter(|_| !again.port_stays) {
        Some(free) => {
            let command = (again.words)(&with_port(&again.args, free));
            Halt::failed_alone(what, format!("{next} Use another port:\n  {command}"))
        }
        None => Halt::failed_then(what, format!("{next} End that program."), &again.same),
    }
}

/// The stop for the hub or the host that stopped with `said`.
pub(super) fn halt(
    role: Role,
    said: &[String],
    port: u16,
    home: &str,
    host: &str,
    again: &Again,
) -> anyhow::Error {
    let name = match role {
        Role::Hub => "the hub, which keeps the fleet's log,",
        _ => "this computer's host, which starts the agents,",
    };
    let what = match said.is_empty() {
        true => format!("{name} stopped as it started. It said nothing before it stopped."),
        false => {
            let said: Vec<String> = said.iter().map(|l| clean(l, home, host)).collect();
            let said = said.join("\n    ");
            format!("{name} stopped as it started. Its last words:\n    {said}")
        }
    };
    let taken = said.iter().any(|l| l.contains("Address already in use"));
    if role == Role::Hub && taken {
        return port_taken(what, port, again);
    }
    let next = format!(
        "Put right what it says; the pane `fleet {}` shows all of it.",
        role.name()
    );
    Halt::failed_then(what, next, &again.same)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_error_below_the_typed_line_is_read_and_no_older_one() {
        let screen = "$ agent-fleet hub --listen 127.0.0.1:1\nError: an older run\n\
                      $ agent-fleet hub --listen 127.0.0.1:2\nagent-fleet hub: new token\n\
                      Error: bind 127.0.0.1:2; pass --listen\n\nCaused by:\n    \
                      Address already in use\nme@box:~$ ";
        assert_eq!(
            error(screen, "hub --listen").unwrap(),
            [
                "Error: bind 127.0.0.1:2; pass --listen",
                "Caused by:",
                "    Address already in use",
            ]
        );
        let panic = "$ x hub --listen y\nthread 'main' panicked at a.rs:1:2:\nno luck\nme$ ";
        assert_eq!(error(panic, "hub --listen").unwrap().len(), 2);
        let silent = "$ x hub --listen y\nagent-fleet hub: listening\nme$ ";
        assert_eq!(error(silent, "hub --listen"), None);
        assert_eq!(
            error("Error: of the shell's own file", "hub --listen"),
            None
        );
    }

    #[test]
    fn what_is_shown_names_no_person_network_or_key() {
        let line = "Error: open /home/jo/x on jo-box (jo): 10.0.0.7:7710, fe80::1, \
                    http://hub.example.net:7710/state http://127.0.0.1:7710/ \
                    token a1b2c3d4e5f6a7b8c9d0a1b2c3d4e5f6a7b8c9d0.";
        assert_eq!(
            clean(line, "/home/jo", "jo-box"),
            "Error: open ~/x on <this computer> (jo): <address>:7710, <address>, \
             http://<address>:7710/state http://127.0.0.1:7710/ token <key>."
        );
        assert_eq!(clean("at 19:05:02: bad", "", ""), "at 19:05:02: bad");
        assert_eq!(
            clean("on Box.Local, box and boxes.", "", "box.local"),
            "on <this computer>, <this computer> and boxes."
        );
        assert_eq!(
            clean("/home/john/x /home/jo/x in /home/jo.", "/home/jo", ""),
            "/home/john/x ~/x in ~."
        );
    }

    #[test]
    fn a_typed_port_is_replaced_and_every_other_choice_kept() {
        let args = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        for typed in ["--port 7710", "--port=7710"] {
            let call = args(&format!("af setup {typed} --repo o/r --agreed x"));
            assert_eq!(
                with_port(&call, 7711),
                args("af setup --repo o/r --agreed x --port 7711")
            );
        }
    }
}
