//! A command line as the log and the board may have it (#2598, #2663): the program and, for one
//! known to have them, its subcommand; for a shell or interpreter the name of the script it runs.
//! Nothing else, as an argument may carry a token, a home path or a person's words, and the log is
//! kept, copied to replicas and read by every agent.

use serde::{Deserialize, Serialize};

/// The herdr verbs that type into a pane: what `hook bash` guards, and the only words kept after
/// `herdr`.
pub(crate) fn herdr_types(noun: &str, verb: &str) -> bool {
    matches!(
        (noun, verb),
        ("pane", "send-text" | "send-keys" | "run") | ("agent", "prompt" | "send-keys")
    )
}

/// A writer's only way to one is `of`. Reading takes any string, or the lines an older host wrote
/// would not load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ShortCmd(String);

impl ShortCmd {
    pub fn of(line: &str) -> Self {
        Self(cut(line))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The program's name alone.
    pub fn program(&self) -> &str {
        self.0.split(' ').next().unwrap_or_default()
    }
}

/// For the tests' events: through `of`, like a writer's.
#[cfg(test)]
impl From<&str> for ShortCmd {
    fn from(line: &str) -> Self {
        Self::of(line)
    }
}

impl std::fmt::Display for ShortCmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn cut(line: &str) -> String {
    const WITH_SUBCOMMAND: [&str; 11] = [
        "agent-fleet",
        "bun",
        "cargo",
        "docker",
        "git",
        "go",
        "make",
        "npm",
        "pnpm",
        "uv",
        "yarn",
    ];
    let plain = |w: &&str| {
        w.len() <= 20
            && w.starts_with(|c: char| c.is_ascii_lowercase())
            && w.chars()
                .all(|c| c.is_ascii_lowercase() || c == '-' || c == ':')
    };
    let mut words = line.split_whitespace();
    let first = words.next().unwrap_or("?");
    // Behind an assignment or `env` a quoted value's words cannot be told from a program's.
    if first.contains('=') || first.ends_with("env") {
        return "env".into();
    }
    let program = first.rsplit('/').next().unwrap_or(first);
    let mut out = program.to_string();
    // Only the word right after it: behind a flag (`-c`, `-m`) a word may be anything.
    let script = |w: &&str| {
        let name = w.rsplit('/').next().unwrap_or(w);
        !w.starts_with('-')
            && name.len() <= 40
            && [".sh", ".py", ".js", ".mjs", ".ts"]
                .iter()
                .any(|end| name.ends_with(end))
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    // `herdr [options] pane|agent <verb> <target> <text>`: the verb, never what it types.
    if ["sh", "bash", "zsh", "python", "python3", "node"].contains(&program) {
        if let Some(file) = words.next().filter(script) {
            out = format!("{out} {}", file.rsplit('/').next().unwrap_or(file));
        }
    } else if program == "herdr" {
        let mut at = words.skip_while(|w| !matches!(*w, "pane" | "agent"));
        if let (Some(noun), Some(verb)) = (at.next(), at.next())
            && herdr_types(noun, verb)
        {
            out = format!("{out} {noun} {verb}");
        }
    } else if WITH_SUBCOMMAND.contains(&program)
        && let Some(sub) = words.next().filter(plain)
    {
        out = format!("{out} {sub}");
        let runs_scripts = matches!(program, "bun" | "npm" | "pnpm" | "yarn") && sub == "run";
        if let Some(script) = words.next().filter(|w| runs_scripts && plain(w)) {
            out = format!("{out} {script}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_line_is_shown_without_its_arguments() {
        for (line, shown) in [
            ("cargo test --bin x -- token", "cargo test"),
            ("bun run build --key s3cret", "bun run build"),
            ("cargo run s3cret", "cargo run"),
            ("/home/u/bin/deploy s3cret", "deploy"),
            ("sh -c TOKEN=s3cret make", "sh"),
            ("env A=one two cargo test", "env"),
            ("TOKEN=s3cret cargo test", "env"),
            ("git https://u:s3cret@host/r", "git"),
            ("cargo s3cret", "cargo"),
            ("bash scripts/x.sh s3cret", "bash x.sh"),
            ("/bin/bash /home/u/tools/e2e.sh", "bash e2e.sh"),
            (
                "python3 /home/u/seed.py --password s3cret",
                "python3 seed.py",
            ),
            ("node build.mjs", "node build.mjs"),
            ("bash -c ./x.sh", "bash"),
            ("python3 -m http.server", "python3"),
            ("sh s3cret", "sh"),
            ("bash a=s3cret.sh", "bash"),
            ("herdr pane send-text w1 s3cret", "herdr pane send-text"),
            ("herdr workspace create --label agent s3cret", "herdr"),
            (
                "/usr/bin/herdr --session s agent prompt a s3cret",
                "herdr agent prompt",
            ),
        ] {
            assert_eq!(ShortCmd::of(line).as_str(), shown, "{line}");
            assert_eq!(ShortCmd::of(shown).as_str(), shown, "cut twice: {line}");
        }
        assert_eq!(ShortCmd::of("cargo test").program(), "cargo");
    }
}
