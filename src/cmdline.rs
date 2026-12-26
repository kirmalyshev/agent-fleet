//! Command lines: one word quoted for a shell, a line or an output cut for a notice, the path
//! of this program to start it again and the commit it was built from. Uses no other module, so every module may use it.

use std::path::{Path, PathBuf};

use anyhow::Result;

/// What a log line says of a text it must not hold (#2272): a message, a screen, a reply.
pub(crate) fn unlogged(s: &str) -> String {
    format!("{} bytes not logged", s.len())
}

/// Another program's words for an error of ours (#2272): a person must still see why it refused.
/// What they quote is left out, they stay on one line, and they are cut at 200 characters. Words
/// that give back what was `sent` (its first 20 characters, or all of a shorter text) are left
/// out whole.
pub(crate) fn foreign(said: &str, sent: &[&str]) -> String {
    let echoes = |text: &&str| {
        let start: String = text.chars().take(20).collect();
        // As it is, and as a JSON answer spells it.
        let spelled = serde_json::to_string(&start).unwrap_or_default();
        !start.trim().is_empty()
            && (said.contains(&start) || said.contains(&spelled[1..spelled.len() - 1]))
    };
    if sent.iter().any(echoes) {
        return unlogged(said);
    }
    let breaks = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    without_quoted(said)
        .chars()
        .map(|c| if breaks(c) { ' ' } else { c })
        .take(200)
        .collect()
}

/// `s` with what it quotes replaced by its length (#2272): serde and the hub's refusals put a
/// value they were given between quotes or backticks, and their own words around it. A `'` opens
/// a quote only at the start of a word, so an apostrophe does not.
pub(crate) fn without_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.char_indices().peekable();
    let mut before = None;
    while let Some((at, c)) = chars.next() {
        out.push(c);
        let opens =
            c == '"' || c == '`' || (c == '\'' && before.is_none_or(|b| b == ' ' || b == '('));
        before = Some(c);
        if !opens {
            continue;
        }
        let start = at + c.len_utf8();
        let mut end = None;
        while let Some((i, d)) = chars.next() {
            if d == '\\' && c == '"' {
                chars.next();
            } else if d == c && (c != '\'' || !chars.peek().is_some_and(|n| n.1.is_alphanumeric()))
            {
                end = Some(i);
                break;
            }
        }
        // A quote that never closes hides the rest.
        out.push_str(&format!("<{} bytes>", end.unwrap_or(s.len()) - start));
        if end.is_some() {
            out.push(c);
        }
    }
    out
}

/// `s` without the user and password of any URL in it: what git and others quote may carry a
/// token there.
pub(crate) fn without_userinfo(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find("://") {
        let (head, tail) = rest.split_at(at + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| c == '/' || c.is_whitespace() || matches!(c, '\'' | '"' | '<' | '>'))
            .unwrap_or(tail.len());
        match tail[..end].rfind('@') {
            Some(user) => {
                out.push_str("***");
                rest = &tail[user..];
            }
            None => rest = tail,
        }
    }
    out + rest
}

/// `a` as one shell word.
pub(crate) fn sh_quote(a: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./:@%+,".contains(c);
    if !a.is_empty() && a.chars().all(plain) {
        return a.to_string();
    }
    format!("'{}'", a.replace('\'', r"'\''"))
}

/// A command line cut to fit a one-line notice.
pub(crate) fn short_cmd(c: &str) -> String {
    const MAX: usize = 120;
    match c.char_indices().nth(MAX) {
        Some((i, _)) => format!("{}…", &c[..i]),
        None => c.to_string(),
    }
}

/// The running binary's path. Linux names a binary replaced under it `<path> (deleted)`.
pub(crate) fn running_exe() -> Result<PathBuf> {
    Ok(not_deleted(std::env::current_exe()?))
}

const RUNNING: &str = "host-build";

/// What tells this build from another: its commit, else its version name.
pub(crate) fn build() -> &'static str {
    COMMIT.unwrap_or(VERSION)
}

/// Written by a host at its start, so that a command beside it knows what runs.
pub(crate) fn note_running_build(data_dir: &std::path::Path) {
    if let Err(e) = std::fs::write(data_dir.join(RUNNING), build()) {
        eprintln!("agent-fleet host: note the build: {e}");
    }
}

pub(crate) fn running_build(data_dir: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(data_dir.join(RUNNING)).ok()
}

/// The path that starts this program, to run now or to write into a file: the running binary's,
/// but for a Homebrew install the one that stays across upgrades. `brew upgrade` removes the
/// versioned folder a process runs from.
pub(crate) fn this_exe() -> Result<PathBuf> {
    let exe = running_exe()?;
    Ok(homebrew_opt(&exe).unwrap_or(exe))
}

/// What a Homebrew install says in place of updating itself (#1834).
pub(crate) const HOMEBREW_UPDATE: &str = "installed with Homebrew: `brew upgrade agent-fleet`";

/// The stable path of this program, when Homebrew installed it.
pub(crate) fn homebrew() -> Option<PathBuf> {
    homebrew_opt(&running_exe().ok()?)
}

/// `<prefix>/opt/agent-fleet/bin/<file>` for a binary at, or linked to,
/// `<prefix>/Cellar/agent-fleet/<version>/bin/<file>`; `None` for every other.
pub(crate) fn homebrew_opt(exe: &Path) -> Option<PathBuf> {
    // macOS names the link that was run, Linux what it points at. Gone already: as named.
    let real = exe.canonicalize().unwrap_or_else(|_| exe.to_path_buf());
    let bin = real.parent()?;
    let formula = bin.parent()?.parent()?;
    let cellar = formula.parent()?;
    let named = |p: &Path, n: &str| p.file_name().is_some_and(|f| f == n);
    (named(bin, "bin") && named(formula, "agent-fleet") && named(cellar, "Cellar")).then(|| {
        let opt = cellar.with_file_name("opt").join("agent-fleet/bin");
        opt.join(real.file_name().unwrap_or_default())
    })
}

pub(crate) fn not_deleted(exe: PathBuf) -> PathBuf {
    exe.to_str()
        .and_then(|s| s.strip_suffix(" (deleted)"))
        .map_or(exe.clone(), PathBuf::from)
}

/// The last 4 KiB of `s`, on a char boundary: herdr or script spew stays a one-line finding.
pub(crate) fn tail(s: &str) -> String {
    tail_bytes(s, 4096)
}

/// The last `n` bytes of `s`, on a char boundary.
pub(crate) fn tail_bytes(s: &str, n: usize) -> String {
    let mut i = s.len().saturating_sub(n);
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    s[i..].to_string()
}

/// `word` occurs in `text` case-insensitively and not as part of a longer word.
pub(crate) fn has_word(text: &str, word: &str) -> bool {
    let (t, w) = (text.as_bytes(), word.as_bytes());
    let edge = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    if w.is_empty() || t.len() < w.len() {
        return false;
    }
    (0..=t.len() - w.len()).any(|i| {
        t[i..i + w.len()].eq_ignore_ascii_case(w)
            && (i == 0 || !edge(t[i - 1]))
            && (i + w.len() == t.len() || !edge(t[i + w.len()]))
    })
}

/// The commit this binary was built from (`build.rs`); `None` outside a git checkout.
pub const COMMIT: Option<&str> = option_env!("AGENT_FLEET_COMMIT");
/// The version this binary carries (`version::named`, from `build.rs`).
pub const VERSION: &str = env!("AGENT_FLEET_VERSION_NAME");

#[cfg(test)]
mod tests {
    #[test]
    fn another_programs_words_stay_on_one_line_and_give_nothing_back() {
        assert_eq!(
            foreign("no such tool\nagent-fleet host: forged\u{1b}[2J", &[]),
            "no such tool agent-fleet host: forged [2J"
        );
        let sent = ["the secret is hunter2, keep it"];
        for said in [
            r#"bad argument "the secret is hunter2, keep it""#,
            "bad argument the secret is hunter2, ke... (cut)",
        ] {
            assert_eq!(foreign(said, &sent), unlogged(said));
        }
        // As a JSON body spells a line break, and all of a text shorter than 20 characters.
        let said = r#"{"text":"one\ntwo"}"#;
        assert_eq!(foreign(said, &["one\ntwo"]), unlogged(said));
        assert_eq!(foreign("got y7 here", &["y7"]), unlogged("got y7 here"));
        // An enter or nothing sent hides nothing.
        assert_eq!(foreign("pane is gone", &["\r", ""]), "pane is gone");
        assert_eq!(foreign(&"é".repeat(300), &sent), "é".repeat(200));
    }

    #[test]
    fn a_log_line_keeps_no_quoted_value() {
        for (said, want) in [
            (
                "unknown field `ghp_x`, expected `id`",
                "unknown field `<5 bytes>`, expected `<2 bytes>`",
            ),
            (
                r#"invalid type: string "a \"b\" c", expected u32"#,
                r#"invalid type: string "<9 bytes>", expected u32"#,
            ),
            ("x's host 'it's' is up", "x's host '<4 bytes>' is up"),
            ("#1 already tracks o/r#2", "#1 already tracks o/r#2"),
            ("missing field `open", "missing field `<4 bytes>"),
        ] {
            assert_eq!(without_quoted(said), want);
        }
    }

    #[test]
    fn a_log_line_keeps_no_text_and_no_credentials() {
        assert_eq!(unlogged("a secret"), "8 bytes not logged");
        for (said, want) in [
            (
                "https://u:ghp_x@host/o/r.git: 403",
                "https://***@host/o/r.git: 403",
            ),
            (
                "see 'https://tok@host' and ssh://git@h/r",
                "see 'https://***@host' and ssh://***@h/r",
            ),
            (
                "https://host/a@b and a@b.org",
                "https://host/a@b and a@b.org",
            ),
            ("://", "://"),
        ] {
            assert_eq!(without_userinfo(said), want);
        }
    }

    use super::*;

    #[test]
    fn a_homebrew_binary_is_started_by_the_path_that_stays_across_upgrades() {
        let t = tempfile::tempdir().unwrap();
        let prefix = t.path().canonicalize().unwrap();
        let cellar = prefix.join("Cellar/agent-fleet/0.2.0/bin");
        std::fs::create_dir_all(&cellar).unwrap();
        std::fs::write(cellar.join("agent-fleet"), "x").unwrap();
        let link = prefix.join("agent-fleet");
        std::os::unix::fs::symlink(cellar.join("agent-fleet"), &link).unwrap();
        let stable = prefix.join("opt/agent-fleet/bin/agent-fleet");
        for exe in [cellar.join("agent-fleet"), link] {
            assert_eq!(
                homebrew_opt(&exe),
                Some(stable.clone()),
                "{}",
                exe.display()
            );
        }
        // Removed by `brew cleanup` while it runs: told from the path alone.
        std::fs::remove_dir_all(prefix.join("Cellar")).unwrap();
        assert_eq!(homebrew_opt(&cellar.join("agent-fleet")), Some(stable));
        for other in [
            "/h/.cargo/bin/agent-fleet",
            "/p/Cellar/other/1.0.0/bin/agent-fleet",
            "/p/agent-fleet/1.0.0/bin/agent-fleet",
            "agent-fleet",
        ] {
            assert_eq!(homebrew_opt(Path::new(other)), None, "{other}");
        }
    }
}
