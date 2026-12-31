//! Session multiplexers (tmux, screen and their like): which process is one, by every name it
//! takes, and the socket a tmux process talks on.

use std::path::Path;

use super::Proc;

/// Session multiplexers a user owns wherever they run. One launched inside the tree
/// daemonizes — reparented, its own session — and keeps the tree as its cwd, which reads
/// exactly like a leftover root; what `stop` would then signal is every pane the server
/// holds, wherever those panes run. A mux is never a leftover and nothing under it is ours.
const MUXES: &[&str] = &["tmux", "screen", "zellij", "abduco", "dtach"];

/// The multiplexer a process called `name` is. The name can be a path, and can carry a suffix
/// (Linux's `tmux: server`), a login's dash or a case (a daemonized `SCREEN`).
pub(crate) fn mux_of(name: &str) -> Option<&'static str> {
    let base = name.rsplit('/').next().unwrap_or(name);
    let base = base.trim_start_matches('-').split(':').next()?;
    MUXES.iter().copied().find(|m| base.eq_ignore_ascii_case(m))
}

/// What the multiplexer process `name` is. Only tmux says that one is a client, and on Linux
/// alone; any other counts as the server.
pub(crate) fn mux_role(name: &str) -> &'static str {
    if name.ends_with(": client") {
        "client"
    } else {
        "server"
    }
}

/// A multiplexer by its name or, where that says nothing, by its argv0.
pub(crate) fn mux_named(p: &Proc) -> bool {
    let argv0 = p.args.as_deref().and_then(|a| a.split_whitespace().next());
    mux_of(&p.name).or_else(|| mux_of(argv0?)).is_some()
}

fn var(env: &[u8], key: &str) -> Option<String> {
    env.split(|&b| b == 0)
        .filter_map(|e| std::str::from_utf8(e).ok())
        .find_map(|e| e.strip_prefix(key)?.strip_prefix('=').map(str::to_string))
}

/// The socket a tmux process with `argv` and `env` talks on. `None`: it cannot be told.
pub(crate) fn tmux_socket(argv: &[String], env: &[u8], uid: u32) -> Option<String> {
    // A title written over the arguments says nothing about the flags.
    if Path::new(argv.first()?).file_name()? != "tmux" {
        return None;
    }
    let (mut path, mut label) = (None, None);
    let mut words = argv[1..].iter();
    while let Some(word) = words.next() {
        let Some(flags) = word.strip_prefix('-').filter(|f| !f.is_empty()) else {
            break;
        };
        let flag = flags.chars().next()?;
        let joined = &flags[flag.len_utf8()..];
        if "SLfcT".contains(flag) {
            let value = match joined {
                "" => words.next()?.clone(),
                joined => joined.to_string(),
            };
            match flag {
                'S' => path = Some(value),
                'L' => label = Some(value),
                _ => {}
            }
        } else if !flags.chars().all(|c| "2CDluvNhV".contains(c)) {
            return None;
        }
    }
    let path = match (path, label) {
        (Some(path), _) => path,
        (None, None) if var(env, "TMUX").is_some() => var(env, "TMUX")?.split(',').next()?.into(),
        (None, label) => {
            let dir = var(env, "TMUX_TMPDIR").filter(|d| !d.is_empty());
            let dir = dir.as_deref().unwrap_or("/tmp");
            format!("{dir}/tmux-{uid}/{}", label.as_deref().unwrap_or("default"))
        }
    };
    Path::new(&path).is_absolute().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_multiplexer_is_known_by_every_name_it_takes() {
        for (name, is) in [
            ("tmux", Some("tmux")),
            ("tmux: server", Some("tmux")),
            ("tmux: client", Some("tmux")),
            ("/opt/homebrew/bin/tmux", Some("tmux")),
            ("-tmux", Some("tmux")),
            ("screen", Some("screen")),
            ("SCREEN", Some("screen")),
            ("/usr/bin/SCREEN", Some("screen")),
            ("zellij", Some("zellij")),
            ("abduco", Some("abduco")),
            ("dtach", Some("dtach")),
            ("tmuxinator", None),
            ("screencapture", None),
            ("bash", None),
            ("", None),
        ] {
            assert_eq!(mux_of(name), is, "{name:?}");
        }
        let named = |name: &str, args: Option<&str>| {
            mux_named(&Proc {
                name: name.into(),
                args: args.map(Into::into),
                ..Default::default()
            })
        };
        assert!(named("", Some("SCREEN -S x")));
        assert!(!named("vim", Some("vim tmux")));
    }
}
