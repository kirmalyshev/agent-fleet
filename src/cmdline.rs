//! Command lines: one word quoted for a shell, a line or an output cut for a notice, the path
//! of this program to start it again and the commit it was built from. Uses no other module, so every module may use it.

use std::path::PathBuf;

use anyhow::Result;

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
pub(crate) fn this_exe() -> Result<PathBuf> {
    Ok(not_deleted(std::env::current_exe()?))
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
