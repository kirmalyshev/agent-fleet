//! `hook bash`: ending a whole multiplexer server, and every agent on it (#2946). Decided from
//! the typed line, the hook's own environment and the paths it names: no hub, and no server is
//! asked. It guards against a slip, not an agent that wants round it.

use std::cell::Cell;
use std::path::{Path, PathBuf};

use super::hook::{Within, base, resolved, scan_cmds_full};
use crate::scratch_host::disposable_of_its_own;

/// What the scanner puts among the assignments of a command run under `env -i`; `-u<NAME>`
/// stands there for one `env` unset.
const CLEARED_ENV: &str = "-i";

/// What the option `word` of `env` takes from the command: all of the environment, or one
/// variable, with what `assigns` set of it before. Returns the words read, 0 for an option that
/// takes nothing away.
pub(super) fn env_cleared(word: &str, next: Option<&String>, assigns: &mut Vec<String>) -> usize {
    let unset = |name: &str, assigns: &mut Vec<String>| {
        assigns.retain(|a| a.split_once('=').is_none_or(|(k, _)| k != name));
        assigns.push(format!("-u{name}"));
    };
    let clear = |assigns: &mut Vec<String>| {
        assigns.clear();
        assigns.push(CLEARED_ENV.to_string());
    };
    if matches!(word, "-" | "--ignore-environment") {
        clear(assigns);
        return 1;
    }
    if let Some(name) = word.strip_prefix("--unset=") {
        unset(name, assigns);
        return 1;
    }
    if word == "--unset" {
        next.inspect(|name| unset(name, assigns));
        return 2;
    }
    let Some(flags) = word.strip_prefix('-').filter(|f| !f.starts_with('-')) else {
        return 0;
    };
    // `-iv`, `-uNAME`, `-iu NAME`: a letter that takes a value takes the rest of the word.
    for (at, flag) in flags.char_indices() {
        match flag {
            'i' => clear(assigns),
            'u' => {
                let joined = &flags[at + 1..];
                if !joined.is_empty() {
                    unset(joined, assigns);
                    return 1;
                }
                next.inspect(|name| unset(name, assigns));
                return 2;
            }
            'C' | 'S' => return 0,
            _ => {}
        }
    }
    1
}

const TMUX_REFUSAL: &str = "agent-fleet: this ends a multiplexer server, or all of it, with \
every agent on it. Your own throwaway tmux server: tmux -S \"$TMPDIR/s\" kill-server \
(a relative path, or a variable other than $TMPDIR and $HOME, is refused: write the whole path). \
What a script started is ended by its own stop command. To end one agent: \
agent-fleet retire <agent>. The real server needs a person: ask your lead.";
const HERDR_REFUSAL: &str = "agent-fleet: this stops herdr, with every agent in it. A throwaway \
herdr of your own, started with the same HOME: env -i HOME=\"$TMPDIR/h\" PATH=\"$PATH\" herdr \
server stop. Start one with AGENT_FLEET_JOB=<your agent id> after env -i too: what it leaves then \
says whose it is. To end one agent: agent-fleet retire <agent>. The real one needs a person: ask \
your lead.";
const UNIT_REFUSAL: &str = "agent-fleet: this stops a unit or a login that agents run in, and \
every agent in it. status and show are free. To end one agent: agent-fleet retire <agent>. \
Stopping it needs a person: ask your lead.";
const UPDATE_REFUSAL: &str = "agent-fleet: herdr update changes the program every agent runs \
in. Ask your lead.";

/// Words after which a command only tells something.
const ASKS: &[&str] = &["--help", "-h", "help"];

type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

/// The refusal of `line`, or `None`: nothing in it ends a server that may hold agents.
pub(super) fn refusal(line: &str, env: Env<'_>) -> Option<String> {
    let said = Cell::new(None);
    let hit = scan_cmds_full(line, 0, Within::default(), &|assigns, w, under| {
        if under.remote {
            return None;
        }
        let call = Call { assigns, env };
        let args = &w[1..];
        let why = match base(&w[0]) {
            "tmux" => call.tmux(args).then_some(TMUX_REFUSAL),
            "herdr" => call.herdr(args),
            "systemctl" => systemctl_ends(args).then_some(UNIT_REFUSAL),
            "loginctl" => args
                .iter()
                .any(|a| LOGIN_ENDS.contains(&a.as_str()))
                .then_some(UNIT_REFUSAL),
            _ => None,
        }?;
        said.set(Some(why));
        Some(w.join(" "))
    })?;
    Some(format!("{}\nBlocked: {hit}", said.get()?))
}

const LOGIN_ENDS: &[&str] = &[
    "terminate-user",
    "kill-user",
    "terminate-session",
    "kill-session",
    "terminate-seat",
];

/// A stop of a unit that agents run in.
fn systemctl_ends(args: &[String]) -> bool {
    const ENDS: &[&str] = &[
        "stop",
        "restart",
        "try-restart",
        "reload-or-restart",
        "kill",
        "disable",
        "mask",
    ];
    args.iter().any(|a| ENDS.contains(&a.as_str())) && args.iter().any(|a| holds_agents(a))
}

/// The unit of the fleet's tmux server, the memory slices agents run in (`platform/linux.rs`),
/// and the user's manager, slice and login sessions, or a glob that may name one.
fn holds_agents(unit: &str) -> bool {
    let ours = ["agent-fleet", "af", "user", "session", "*"];
    unit.starts_with("agent-fleet") && unit.contains("tmux")
        || unit.contains('*') && ours.iter().any(|p| unit.starts_with(p))
        || unit == "af.slice"
        || unit == "user.slice"
        // `$(id -u)` cuts the name after the `@`.
        || unit.starts_with("user@")
        || (unit.starts_with("af-") || unit.starts_with("user-")) && unit.ends_with(".slice")
        || unit.starts_with("session-") && unit.ends_with(".scope")
}

/// Whose server a tmux command talks to.
#[derive(Clone, Copy, PartialEq)]
enum Server {
    /// Proven the agent's own, or a name no fleet uses.
    Own,
    /// tmux's default server: no fleet agent lives there.
    Default,
    /// The fleet's, the one the agent runs in, or one the line does not let us read.
    Fleet,
}

/// One command of the line, with what was set for it alone.
struct Call<'a> {
    assigns: &'a [String],
    env: Env<'a>,
}

impl Call<'_> {
    fn assigned(&self, key: &str) -> Option<&str> {
        self.assigns
            .iter()
            .rev()
            .find_map(|a| a.strip_prefix(key)?.strip_prefix('='))
    }

    fn cleared(&self) -> bool {
        self.assigns.iter().any(|a| a == CLEARED_ENV)
    }

    /// What the hook's environment passes on to this command.
    fn inherited(&self, key: &str) -> Option<String> {
        let unset = self
            .assigns
            .iter()
            .any(|a| a.strip_prefix("-u") == Some(key));
        (!self.cleared() && !unset)
            .then(|| (self.env)(key))
            .flatten()
    }

    /// `word` as the shell would give it: `None` for what only the shell can say.
    fn expand(&self, word: &str) -> Option<String> {
        let mut out = word.to_string();
        for key in ["TMPDIR", "HOME"] {
            let Some(value) = (self.env)(key).filter(|v| !v.is_empty()) else {
                continue;
            };
            out = out.replace(&format!("${{{key}}}"), &value);
            // `$HOMEDIR` is another variable.
            let plain = format!("${key}");
            let mut parts = out.split(&plain);
            let mut next = parts.next().unwrap_or_default().to_string();
            for part in parts {
                let other = part.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_');
                next.push_str(if other { &plain } else { &value });
                next.push_str(part);
            }
            out = next;
        }
        (!out.contains(['$', '`', '*', '~'])).then_some(out)
    }

    /// The folder `dir` names, with its links followed, when it is a disposable one of its own.
    fn scratch(&self, dir: &str) -> Option<PathBuf> {
        let dir = PathBuf::from(self.expand(dir)?);
        (dir.is_absolute() && disposable_of_its_own(&dir))
            .then(|| dir.canonicalize().ok())
            .flatten()
    }

    fn server(&self, socket: Option<&str>, name: Option<&str>) -> Server {
        let tmux = match self.assigned("TMUX") {
            Some(set) => self.expand(set),
            None => self.inherited("TMUX"),
        };
        let current = tmux
            .as_deref()
            .and_then(|t| t.split(',').next())
            .filter(|p| !p.is_empty());
        if let Some(socket) = socket {
            return self.socket_server(socket, current);
        }
        let name = match name.map(|n| self.expand(n)) {
            Some(None) => return Server::Fleet,
            Some(Some(n)) => Some(n),
            None => None,
        };
        if name.is_none() && current.is_some() {
            return Server::Fleet;
        }
        // Only a folder this line sets: the inherited one may hold the live servers. tmux goes
        // to `/tmp` when the folder is gone, so it has to be there.
        let lasting = (self.env)("TMUX_TMPDIR").and_then(|d| Path::new(&d).canonicalize().ok());
        if let Some(own) = self.assigned("TMUX_TMPDIR").and_then(|d| self.scratch(d))
            && Some(&own) != lasting.as_ref()
        {
            return Server::Own;
        }
        match name.as_deref() {
            None | Some("default") => Server::Default,
            Some(n) if n.starts_with("agent-fleet-") => Server::Fleet,
            Some(_) => Server::Own,
        }
    }

    fn socket_server(&self, socket: &str, current: Option<&str>) -> Server {
        let Some(path) = self.expand(socket).map(PathBuf::from) else {
            return Server::Fleet;
        };
        let Some(real) = path.is_absolute().then(|| resolved(&path)).flatten() else {
            return Server::Fleet;
        };
        if current.and_then(|c| resolved(Path::new(c))).as_ref() == Some(&real) {
            return Server::Fleet;
        }
        let Some(dir) = real.parent() else {
            return Server::Fleet;
        };
        // SAFETY: getuid has no precondition and cannot fail.
        let user = format!("tmux-{}", unsafe { libc::getuid() });
        let usual = [Some("/tmp".to_string()), (self.env)("TMUX_TMPDIR")]
            .into_iter()
            .flatten()
            .filter_map(|d| Path::new(&d).canonicalize().ok())
            .any(|d| d.join(&user) == dir);
        match usual {
            true if real.file_name().is_some_and(|n| n == "default") => Server::Default,
            false if disposable_of_its_own(dir) => Server::Own,
            _ => Server::Fleet,
        }
    }

    /// Whether `tmux <args>` ends a server, or sessions, that may hold agents.
    fn tmux(&self, args: &[String]) -> bool {
        let (mut socket, mut name, mut i) = (None, None, 0);
        while let Some(flags) = args.get(i).and_then(|a| a.strip_prefix('-')) {
            i += 1;
            let Some(at) = flags.find(['c', 'f', 'L', 'S', 'T']) else {
                continue;
            };
            let value = match &flags[at + 1..] {
                "" => {
                    i += 1;
                    args.get(i - 1).map(String::as_str)
                }
                joined => Some(joined),
            };
            match &flags[at..at + 1] {
                "S" => socket = value,
                "L" => name = value,
                _ => {}
            }
        }
        // `a \; b`, `a ';' b` and `a\; b` are two commands of one tmux.
        let mut commands = vec![Vec::new()];
        for word in args.get(i..).unwrap_or_default() {
            let (word, ends) = match word.strip_suffix(';') {
                Some(before) => (before, true),
                None => (word.as_str(), false),
            };
            if !word.is_empty() {
                commands.last_mut().expect("never empty").push(word);
            }
            if ends {
                commands.push(Vec::new());
            }
        }
        let server = self.server(socket, name);
        server != Server::Own && commands.iter().any(|c| ends(c, server))
    }

    /// The refusal of `herdr <args>`.
    fn herdr(&self, args: &[String]) -> Option<&'static str> {
        let mut words = Vec::new();
        let mut it = args.iter().map(String::as_str);
        while let Some(a) = it.next() {
            match a {
                "--session" | "--remote-keybindings" => drop(it.next()),
                // Another machine's herdr. `--remote-keybindings` is not such an option.
                "--machine" | "--remote" => return None,
                _ if a.starts_with("--machine=") || a.starts_with("--remote=") => return None,
                _ if ASKS.contains(&a) => return None,
                _ if a.starts_with('-') => {}
                _ => words.push(a),
            }
        }
        match words.as_slice() {
            ["update", ..] => Some(UPDATE_REFUSAL),
            ["server", "stop", ..] | ["session", "stop" | "delete", ..] => {
                (!self.own_herdr()).then_some(HERDR_REFUSAL)
            }
            _ => None,
        }
    }

    /// Proven another herdr than the agent's: nothing of its environment, a disposable `HOME`.
    fn own_herdr(&self) -> bool {
        let own = |d| self.scratch(d).is_some();
        self.cleared()
            && self.assigned("HOME").is_some_and(own)
            && !self.assigns.iter().any(|a| a.starts_with("HERDR_"))
            && self.assigned("XDG_CONFIG_HOME").is_none_or(own)
    }
}

/// Whether the tmux command `words` ends what `server` may hold.
fn ends(words: &[&str], server: Server) -> bool {
    let Some((&verb, args)) = words.split_first() else {
        return false;
    };
    if args.iter().any(|a| ASKS.contains(a)) {
        return false;
    }
    // tmux takes any prefix that names one command.
    let is = |full: &str, shortest: &str| full.starts_with(verb) && verb.starts_with(shortest);
    // Its flags, and whether `-t` names a target.
    let flags: String = args
        .iter()
        .filter_map(|a| a.strip_prefix('-'))
        .map(|f| f.split('t').next().unwrap_or_default())
        .collect();
    let named = args.iter().any(|a| a.starts_with('-') && a.contains('t'));
    let others = flags.contains('a');
    if is("kill-server", "kill-ser") {
        true
    } else if is("kill-session", "kill-ses") {
        server == Server::Fleet || others || !named
    } else if is("kill-window", "kill-w") || verb == "killw" {
        others || server == Server::Default && !named
    } else if is("kill-pane", "kill-p") || verb == "killp" {
        others && server == Server::Fleet
    } else {
        false
    }
}

#[cfg(test)]
mod tests;
