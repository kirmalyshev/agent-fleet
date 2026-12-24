//! Command lines: one word quoted for a shell, a line cut for a notice, and the path of this
//! program to start it again. Uses no other module, so every module may use it.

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

/// The commit this binary was built from (`build.rs`); `None` outside a git checkout.
pub const COMMIT: Option<&str> = option_env!("AGENT_FLEET_COMMIT");
