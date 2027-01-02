//! `hook bash`: the shell-line reading behind it, and its refusals of raw kills, agents started
//! outside herdr, herdr writes into another agent's pane and — in an agent pane whose cwd is a
//! repository's own checkout — commands that move that checkout's HEAD.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::agents;
use crate::program::{self, OneShot, Program};

/// The words of each simple command in a shell line, roughly: quotes group words, separators
/// (`;` `&` `|` newline, parentheses, backticks) split commands.
/// The `EOF` of `<<EOF`, `<<-EOF`, `<< EOF` or `cat<<EOF` — the word is already unquoted.
/// `<<<` (here-string) has no body, and `<<` inside a quoted word is not a redirect.
fn heredoc_marker(w: &str) -> Option<Option<String>> {
    let i = w.find("<<")?;
    let rest = &w[i + 2..];
    if rest.starts_with('<') || rest.starts_with(' ') {
        return None;
    }
    let rest = rest.strip_prefix('-').unwrap_or(rest);
    if rest.is_empty() {
        Some(None) // `<< EOF`: the delimiter is the next word
    } else if rest
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'|'))
    {
        Some(Some(rest.to_string()))
    } else {
        None
    }
}

/// Whether a `#` after `prev`, outside quotes and here-documents, opens a comment: only at the
/// start of a word, so not in `a#b`, `$#` or `${#a}` (#2944).
pub(super) fn comment_starts(prev: Option<char>) -> bool {
    matches!(
        prev,
        None | Some(' ' | '\t' | '\n' | ';' | '&' | '|' | '(' | ')')
    )
}

/// What a reading takes a `#` at the start of a word for.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Hash {
    /// A comment, but not where the shells have none: in `${…}`, `[[ … ]]` and `((…))`.
    Known,
    /// A comment wherever it stands: for where [`Hash::Known`] takes one of those to be open
    /// and it is not.
    Comment,
    /// A word: for the places without comments that this reader does not know.
    Word,
}

/// The words of each simple command in `line`. Where a comment starts is the shell's to say, so
/// a line with a `#` is read each way and every command of any reading is judged: what a wrong
/// guess skips, another reading holds. The commands only the second or third reading has come
/// after all of the first, once each.
fn commands(line: &str) -> Vec<Found> {
    let mut cmds = placed(line, Hash::Known);
    if line.contains('#') {
        // Where each command was seen; more than what is in `cmds` if a repeat was left out.
        let mut seen: HashMap<Vec<String>, HashSet<usize>> = HashMap::new();
        for c in &cmds {
            seen.entry(c.words.clone()).or_default().insert(c.at);
        }
        let mut left_out = HashSet::new();
        for how in [Hash::Comment, Hash::Word] {
            for c in placed(line, how) {
                let places = seen.entry(c.words.clone()).or_default();
                let new = places.is_empty();
                if places.insert(c.at) {
                    if new {
                        cmds.push(c);
                    } else {
                        left_out.insert(c.words);
                    }
                }
            }
        }
        for c in &mut cmds {
            c.elsewhere = left_out.contains(&c.words);
        }
    }
    cmds
}

/// A simple command of a line.
struct Found {
    words: Vec<String>,
    /// Where its first word ends, in characters.
    at: usize,
    /// Another reading has the same words at another place too.
    elsewhere: bool,
}

/// One reading of `line`.
pub(super) fn reading(line: &str, hash: Hash) -> Vec<Vec<String>> {
    placed(line, hash).into_iter().map(|c| c.words).collect()
}

fn placed(line: &str, hash: Hash) -> Vec<Found> {
    let found = |at, words| Found {
        words,
        at,
        elsewhere: false,
    };
    let (mut cmds, mut cmd, mut word) = (Vec::new(), Vec::new(), String::new());
    let mut quoted = false;
    // Set after an unquoted redirect operator: the next word is its target, not an argument.
    let mut skip = false;
    // Heredoc delimiters queued by `<<` markers. Their bodies begin at the next line.
    let mut heredoc: std::collections::VecDeque<String> = Default::default();
    // The word holds a `<<` outside quotes; the next word names a delimiter.
    let (mut marked, mut names) = (false, false);
    let all: Vec<char> = line.chars().collect();
    let mut chars = all.iter().copied().peekable();
    // Where the first word of `cmd` ended.
    let mut start = None;
    // Where the bodies being skipped began.
    let mut body = None;
    // A body that was never closed: from there on everything is read as commands.
    let mut unclosed = false;
    // Parentheses deep in `((…))`, where `<<` is a shift.
    let mut arith = 0u32;
    // The character before this one, and whether a backtick is open: it ends a comment.
    let (mut prev, mut ticked) = (None, false);
    // How many `${` are open, and whether a `[[` is: neither holds a comment.
    let (mut braced, mut testing) = (0u32, false);
    let mut end_word = |cmd: &mut Vec<String>,
                        word: &mut String,
                        quoted: &mut bool,
                        skip: &mut bool,
                        marked: &mut bool,
                        heredoc: &mut std::collections::VecDeque<String>| {
        if !word.is_empty() || *quoted {
            let w = std::mem::take(word);
            let marked = std::mem::take(marked);
            if std::mem::take(&mut names) {
                heredoc.push_back(w.clone());
            } else if marked {
                match heredoc_marker(&w) {
                    Some(Some(d)) => heredoc.push_back(d),
                    Some(None) => names = true,
                    None => {}
                }
            }
            if !std::mem::take(skip) {
                cmd.push(w);
            }
        }
        *quoted = false;
    };
    loop {
        if start.is_none() && !cmd.is_empty() {
            start = Some(all.len() - chars.len());
        }
        if let Some(back) = &body
            && let Some(d) = heredoc.front()
        {
            if chars.peek().is_none() {
                chars = Clone::clone(back);
                heredoc.clear();
                (body, unclosed) = (None, true);
                continue;
            }
            // The whole line is heredoc body (or the delimiter that ends it).
            let mut l = String::new();
            for c in chars.by_ref() {
                if c == '\n' {
                    break;
                }
                l.push(c);
            }
            if l.trim_start_matches('\t') == *d {
                heredoc.pop_front();
                if heredoc.is_empty() {
                    body = None;
                }
            }
            continue;
        }
        let Some(c) = chars.next() else {
            break;
        };
        let before = prev.replace(c);
        ticked ^= c == '`';
        match c {
            '#' if hash != Hash::Word
                && word.is_empty()
                && !quoted
                && (hash == Hash::Comment || (braced == 0 && arith == 0 && !testing))
                && (comment_starts(before)
                    || (ticked && before == Some('`'))
                    // zsh ends a `{ … }` group there; `${x}#y` goes on, so only this reading.
                    || (hash == Hash::Comment && before == Some('}'))) =>
            {
                while chars
                    .next_if(|&c| c != '\n' && !(ticked && c == '`'))
                    .is_some()
                {}
            }
            // A quote that is never closed quotes nothing: what follows is read as commands
            // too. There is no later one of its kind, so this goes back once a kind.
            '\'' | '"' => {
                let (back, len) = (chars.clone(), word.len());
                let mut closed = false;
                while let Some(q) = chars.next() {
                    match q {
                        q if q == c => {
                            closed = true;
                            break;
                        }
                        '\\' if c == '"' => word.extend(chars.next()),
                        _ => word.push(q),
                    }
                }
                if closed {
                    quoted = true;
                } else {
                    word.truncate(len);
                    chars = back;
                }
            }
            '\\' => word.extend(chars.next()),
            // An unquoted redirect (`2>&1`, `>f`, `< f`) is the shell's, no argument of the
            // command. `<<` (heredoc, here-string) and `<(`/`>(` stay as they were.
            '<' | '>'
                if !(c == '<' && (chars.peek() == Some(&'<') || word.ends_with('<')))
                    && chars.peek() != Some(&'(') =>
            {
                if word.bytes().all(|b| b.is_ascii_digit()) && !quoted {
                    word.clear(); // the fd: `2>`
                } else {
                    end_word(
                        &mut cmd,
                        &mut word,
                        &mut quoted,
                        &mut skip,
                        &mut marked,
                        &mut heredoc,
                    );
                }
                if c == '>' && matches!(chars.peek(), Some('>' | '|')) {
                    chars.next();
                }
                if chars.peek() == Some(&'&') {
                    chars.next(); // `>&1`, `>&-`: a descriptor, not a file
                    while chars.next_if(|c| c.is_ascii_digit() || *c == '-').is_some() {}
                } else {
                    skip = true;
                }
            }
            ' ' | '\t' => end_word(
                &mut cmd,
                &mut word,
                &mut quoted,
                &mut skip,
                &mut marked,
                &mut heredoc,
            ),
            ';' | '&' | '|' | '\n' | '(' | ')' | '`' | '{' | '}' => {
                // `before` is the character read before: an escaped `$` is not one.
                if c == '{' && before == Some('$') {
                    braced += 1;
                } else if c == '}' {
                    braced = braced.saturating_sub(1);
                }
                testing &= c != '\n';
                if c == '(' && word == "$" {
                    word.clear();
                }
                end_word(
                    &mut cmd,
                    &mut word,
                    &mut quoted,
                    &mut skip,
                    &mut marked,
                    &mut heredoc,
                );
                skip = false;
                if c == '(' && (arith > 0 || chars.peek() == Some(&'(')) {
                    arith += 1;
                } else if c == ')' {
                    arith = arith.saturating_sub(1);
                }
                if !cmd.is_empty() {
                    let at = start.take().unwrap_or(all.len() - chars.len());
                    cmds.push(found(at, std::mem::take(&mut cmd)));
                }
                if c == '\n' && !heredoc.is_empty() {
                    body = Some(chars.clone());
                }
            }
            _ => {
                marked |= c == '<' && word.ends_with('<') && arith == 0 && !unclosed;
                // `[[` opens a test only where a command starts.
                let starts = |w: &String| {
                    matches!(
                        w.as_str(),
                        "if" | "then" | "else" | "elif" | "while" | "until" | "do" | "!" | "time"
                    )
                };
                if c == '[' && word == "[" && cmd.iter().all(starts) {
                    testing = true;
                } else if c == ']' && word == "]" {
                    testing = false;
                }
                word.push(c);
            }
        }
    }
    end_word(
        &mut cmd,
        &mut word,
        &mut quoted,
        &mut skip,
        &mut marked,
        &mut heredoc,
    );
    if !cmd.is_empty() {
        cmds.push(found(start.unwrap_or(all.len()), cmd));
    }
    cmds
}

const KILLERS: &[&str] = &["kill", "pkill", "killall"];
/// Wrapper options that take the next word as their value, per wrapper (`sudo -n` is a flag,
/// `nice -n 5` takes one).
fn value_opts(wrapper: &str) -> &'static [&'static str] {
    match wrapper {
        "timeout" => &["-k", "-s"],
        "nice" => &["-n"],
        "exec" => &["-a"],
        "sudo" | "doas" => &[
            "-u", "-g", "-h", "-p", "-C", "-D", "-R", "-T", "-U", "-r", "-t", "--user", "--group",
            "--chdir", "--chroot",
        ],
        "env" => &["-u", "-S", "-C", "--unset", "--chdir"],
        "stdbuf" => &["-i", "-o", "-e"],
        "xargs" => &["-n", "-s", "-P", "-I", "-i", "-L", "-d"],
        _ => &[],
    }
}

/// `timeout`'s duration: `10`, `10.5s`, `2m`, `1h`, `1d`.
fn is_duration(w: &str) -> bool {
    let (num, unit) = w
        .find(|c: char| c.is_ascii_alphabetic())
        .map_or((w, ""), |i| w.split_at(i));
    !num.is_empty() && num.parse::<f64>().is_ok() && matches!(unit, "" | "s" | "m" | "h" | "d")
}
/// Words that run the command after them.
pub(super) const WRAPPERS: &[&str] = &[
    "sudo", "doas", "nohup", "command", "builtin", "exec", "env", "nice", "setsid", "time",
    "timeout", "xargs", "stdbuf", "then", "do", "else", "if", "elif", "while", "until", "!",
];
pub(super) const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish"];

pub(super) fn base(w: &str) -> &str {
    w.rsplit('/').next().unwrap_or(w)
}

pub(super) fn is_assignment(w: &str) -> bool {
    w.split_once('=').is_some_and(|(k, _)| {
        !k.is_empty()
            && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !k.starts_with(|c: char| c.is_ascii_digit())
    })
}

/// The options of `agent-fleet` that take a value and stand anywhere before a trailing command; a
/// test holds them against the command line itself.
const OWN_VALUED: &[&str] = &[
    "--instance",
    "--hub",
    "--token-file",
    "--as",
    "--project",
    "--host-name",
];

/// The foreign command line behind one of our own commands.
pub(super) struct Behind<'a> {
    pub words: &'a [String],
    /// It waits in the machine's queue.
    pub queued: bool,
}

/// The one reader of the words behind `agent-fleet run` and `agent-fleet hook statusline`, with or
/// without `--`. `host-launch` keeps the program apart from its words: [`launched`]. Our other
/// commands run no words of their caller: they are text, names, or arguments of a program that a
/// file names.
pub(super) fn behind_own(words: &[String]) -> Option<Behind<'_>> {
    if base(words.first()?) != "agent-fleet" {
        return None;
    }
    let mut i = 1;
    let mut queued = false;
    let mut options = |i: &mut usize| {
        while let Some(a) = words.get(*i).filter(|a| a.starts_with('-') && *a != "--") {
            queued |= a == "--heavy";
            *i += if OWN_VALUED.contains(&a.as_str()) {
                2
            } else {
                1
            };
        }
    };
    options(&mut i);
    if words.get(i)? == "hook" {
        i += 1;
        options(&mut i);
        words.get(i).filter(|a| *a == "statusline")?;
    } else {
        words.get(i).filter(|a| *a == "run")?;
    }
    i += 1;
    options(&mut i);
    if words.get(i).is_some_and(|a| a == "--") {
        i += 1;
    }
    let words = words.get(i..).filter(|w| !w.is_empty())?;
    Some(Behind { words, queued })
}

/// Whether `wrappers`, what stood before a command, has one of ours: the command is a program of
/// its own then, so a `cd` there moves nothing that follows.
pub(super) fn has_own(wrappers: &[String]) -> bool {
    wrappers.iter().any(|w| base(w) == "agent-fleet")
}

/// The line `agent-fleet host-launch … --exe <program> … -- <args>` runs.
pub(super) fn launched(w: &[String]) -> Option<String> {
    if base(w.first()?) != "agent-fleet" || !w.iter().any(|a| a == "host-launch") {
        return None;
    }
    let end = w.iter().position(|a| a == "--").unwrap_or(w.len());
    let exe = w[..end]
        .iter()
        .enumerate()
        .find_map(|(i, a)| match a.as_str() {
            "--exe" => w.get(i + 1).map(String::as_str),
            a => a.strip_prefix("--exe="),
        })?;
    let args = w.get(end + 1..).unwrap_or_default().iter();
    let line = std::iter::once(exe).chain(args.map(String::as_str));
    Some(line.map(in_quotes).collect::<Vec<_>>().join(" "))
}

fn in_quotes(w: &str) -> String {
    format!("'{}'", w.replace('\'', r"'\''"))
}

/// A simple command without the assignments and wrappers before it, and those assignments. Our own
/// commands that run a foreign one are wrappers too ([`behind_own`]).
pub(super) fn stripped(words: &[String]) -> (Vec<String>, &[String]) {
    let mut w: &[String] = words;
    let mut assigns: Vec<String> = Vec::new();
    loop {
        // `base` would cut `GIT_DIR=/r/.git` at its last `/`, so test the raw word.
        match w.first().map(|s| {
            if is_assignment(s) {
                s.as_str()
            } else {
                base(s)
            }
        }) {
            Some(f) if is_assignment(f) => {
                assigns.push(w[0].clone());
                w = &w[1..];
            }
            // `command -v|-V` asks where a program lives; it runs nothing.
            Some("command") if matches!(w.get(1).map(String::as_str), Some("-v" | "-V")) => {
                break;
            }
            Some(f) if WRAPPERS.contains(&f) => {
                let opts = value_opts(f);
                w = &w[1..];
                while let Some(a) = w.first() {
                    if a.starts_with('-') {
                        let taken = if f == "env" {
                            super::mux_stop::env_cleared(a, w.get(1), &mut assigns)
                        } else {
                            0
                        };
                        if taken > 0 {
                            w = &w[taken.min(w.len())..];
                            continue;
                        }
                        // Options that take a value lose it too: `sudo -u bob`, `exec -a x`,
                        // `env -u FOO`, `timeout -k 2`.
                        w = &w[if opts.contains(&a.as_str()) { 2 } else { 1 }.min(w.len())..];
                    } else {
                        if is_assignment(a) {
                            assigns.push(a.clone());
                        } else if !(a.parse::<f64>().is_ok() || is_duration(a)) {
                            break;
                        }
                        w = &w[1..];
                    }
                }
            }
            _ => match behind_own(w) {
                Some(behind) => w = behind.words,
                None => break,
            },
        }
    }
    (assigns, w)
}

/// Whether a command behind `wrappers` waits in the machine's queue.
fn is_queued(words: &[String], wrappers: usize) -> bool {
    (0..wrappers).any(|i| behind_own(&words[i..]).is_some_and(|b| b.queued))
}

/// The command `env -S <value> …` runs, as a line: what was set and cleared before it, the value,
/// which `env` splits into words itself, and the words after it. `None` without that option.
fn env_split(words: &[String]) -> Option<String> {
    let (_, w) = stripped(words);
    let wrappers = &words[..words.len() - w.len()];
    // Only the first: a later one is in the line this returns.
    (0..wrappers.len())
        .filter(|&i| base(&words[i]) == "env")
        .find_map(|i| env_split_at(stripped(&words[..i]).0, &words[i + 1..]))
}

/// `env_split` for the `env` whose arguments are `args`.
fn env_split_at(mut assigns: Vec<String>, args: &[String]) -> Option<String> {
    let mut i = 0;
    let (value, rest) = loop {
        let a = args.get(i)?;
        let next = args.get(i + 1);
        if is_assignment(a) {
            assigns.push(a.clone());
            i += 1;
        } else if let Some(long) = a.strip_prefix("--") {
            let (name, value) = long
                .split_once('=')
                .map_or((long, None), |(n, v)| (n, Some(v)));
            // GNU env takes any clear beginning of the name.
            if !name.is_empty() && "split-string".starts_with(name) {
                break match value {
                    Some(v) => (v, i + 1),
                    None => (next?.as_str(), i + 2),
                };
            }
            let takes = value.is_none() && matches!(name, "unset" | "chdir" | "argv0");
            super::mux_stop::env_cleared(a, next, &mut assigns);
            i += if takes { 2 } else { 1 };
        } else {
            let flags = a.strip_prefix('-')?;
            super::mux_stop::env_cleared(a, next, &mut assigns);
            // A letter that takes a value takes the rest of the word, else the next one.
            let Some(at) = flags.find(['u', 'C', 'S', 'a', 'P']) else {
                i += 1;
                continue;
            };
            let joined = &flags[at + 1..];
            match (flags[at..].starts_with('S'), joined.is_empty()) {
                (true, true) => break (next?.as_str(), i + 2),
                (true, false) => break (joined, i + 1),
                (false, alone) => i += if alone { 2 } else { 1 },
            }
        }
    };
    let quoted = |w: &String| in_quotes(w);
    let mut line = vec!["env".to_string()];
    line.extend(assigns.iter().map(quoted));
    // `\_` is its way to write a space.
    line.push(value.replace(r"\_", " "));
    line.extend(args.get(rest..).unwrap_or_default().iter().map(quoted));
    Some(line.join(" "))
}

/// The line `ssh <options> <host> …` runs on that host.
pub(super) fn ssh_line(w: &[String]) -> String {
    let mut i = 1;
    while let Some(a) = w.get(i).filter(|a| a.starts_with('-')) {
        let takes = a.len() == 2 && "bcDEeFIiJLlmOopQRSWw".contains(&a[1..]);
        i += if takes { 2 } else { 1 };
    }
    w.get(i + 1..).unwrap_or_default().join(" ")
}

/// Each simple command in `line` gets `hit` on its argv stripped of assignments and wrappers, and
/// whether it runs on another machine (inside `ssh <host>`);
/// `hit` also sees what `sh -c`, `eval`, `ssh <host>`, `env -S` and `find -exec` hide inside,
/// recursed 4 deep. Best effort, not a sandbox: it guards against a slip.
fn scan_cmds<T>(
    line: &str,
    depth: u32,
    remote: bool,
    hit: &impl Fn(&[String], bool) -> Option<T>,
) -> Option<T> {
    let within = Within {
        remote,
        queued: false,
    };
    scan_cmds_full(line, depth, within, &|_, w, within| hit(w, within.remote))
}

/// What a command runs under.
#[derive(Clone, Copy, Default)]
pub(super) struct Within {
    /// On another machine.
    pub remote: bool,
    /// In a job of the machine's queue.
    pub queued: bool,
}

/// `scan_cmds`, with the environment assignments (`FOO=bar`, before the command or behind a
/// wrapper like `env`) each command carried, for a guard whose answer they change.
pub(super) fn scan_cmds_full<T>(
    line: &str,
    depth: u32,
    under: Within,
    hit: &impl Fn(&[String], &[String], Within) -> Option<T>,
) -> Option<T> {
    walk(
        line,
        depth,
        under,
        None,
        &Place::default(),
        &mut |_, a, w, r| hit(a, w, r),
    )
}

/// Where a command stands: its place in the line, then in the line hidden there, and so on.
#[derive(Clone, Default)]
struct Place {
    at: Vec<usize>,
    /// The `env -S`, or the command of ours that runs it, it is inside of: a `cd` in there moves
    /// nothing outside.
    env: Vec<usize>,
    /// `at` does not say whether it comes before another command.
    unclear: bool,
}

/// Runs `hit` on each command of `line` and of the lines hidden in it, of one reading all the way
/// down, or with no `how` of all readings joined (`commands`).
fn walk<T>(
    line: &str,
    depth: u32,
    under: Within,
    how: Option<Hash>,
    within: &Place,
    hit: &mut impl FnMut(&Place, &[String], &[String], Within) -> Option<T>,
) -> Option<T> {
    if depth > 4 {
        return None;
    }
    let cmds = match how {
        None => commands(line),
        Some(how) => placed(line, how),
    };
    for Found {
        words,
        at,
        elsewhere,
    } in cmds
    {
        let mut place = within.clone();
        place.at.push(at);
        place.unclear |= elsewhere;
        let (assigns, w) = stripped(&words);
        let wrappers = words.len() - w.len();
        let mut under = under;
        under.queued |= is_queued(&words, wrappers);
        if has_own(&words[..wrappers]) {
            place.env = place.at.clone();
        }
        if !w.is_empty()
            && let Some(found) = hit(&place, assigns.as_slice(), w, under)
        {
            return Some(found);
        }
        let first = w.first().map_or("", |s| base(s));
        let inner: Vec<String> = if SHELLS.contains(&first) {
            w.iter()
                .position(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('c'))
                .and_then(|i| w.get(i + 1))
                .into_iter()
                .cloned()
                .collect()
        } else if first == "eval" {
            vec![w[1..].join(" ")]
        } else if first == "ssh" {
            vec![ssh_line(w)]
        } else if let Some(line) = launched(w) {
            place.env = place.at.clone();
            vec![line]
        } else {
            w.iter()
                .enumerate()
                .filter(|(_, a)| matches!(a.as_str(), "-exec" | "-execdir" | "-ok"))
                .map(|(i, _)| w[i + 1..].join(" "))
                .collect()
        };
        let split = env_split(&words);
        // Two lines hidden in one command: their places do not compare.
        place.unclear |= inner.len() + usize::from(split.is_some()) > 1;
        if let Some(split) = split {
            let mut inside = place.clone();
            inside.env = place.at.clone();
            if let Some(found) = walk(&split, depth + 1, under, how, &inside, hit) {
                return Some(found);
            }
        }
        under.remote |= first == "ssh";
        if let Some(found) = inner
            .iter()
            .find_map(|s| walk(s, depth + 1, under, how, &place, hit))
        {
            return Some(found);
        }
    }
    None
}

/// The first raw kill in a shell line: `kill`, `pkill` or `killall` run as a command, also behind
/// `sudo`/`xargs`/`timeout`…, inside `sh -c`, `eval`, `find -exec` and `ssh <host> …`. `kill -0`
/// and `kill -l` signal nothing and pass.
pub(super) fn raw_kill(line: &str) -> Option<String> {
    scan_cmds(line, 0, false, &|w: &[String], _| {
        let first = base(&w[0]);
        let harmless = first == "kill"
            && w.get(1)
                .is_some_and(|a| matches!(a.as_str(), "-0" | "-l" | "-L"));
        (KILLERS.contains(&first) && !harmless).then(|| w.join(" "))
    })
}

/// The read-only and admin forms of an agent program — anything else starts a session.
fn agent_admin(w: &[String]) -> bool {
    let args = &w[1..];
    let own = Program::of_process(base(&w[0])).map_or(&[][..], |p| p.commands.admin);
    if args.first().is_some_and(|a| own.contains(&a.as_str())) {
        return true;
    }
    match args {
        [] => false,
        [f] => matches!(
            f.as_str(),
            "--version" | "-V" | "-v" | "version" | "--help" | "-h" | "help" | "doctor" | "models"
        ),
        [f, r, ..] => match f.as_str() {
            "doctor" | "models" => true,
            "auth" => r == "status",
            "mcp" => r == "list" || r == "get",
            "update" => r == "--check",
            _ => false,
        },
    }
}

/// A one-shot run that answers and exits, such as `claude -p …` or `codex exec …`.
fn agent_oneshot(w: &[String]) -> bool {
    match Program::of_process(base(&w[0])).map(|p| &p.commands.one_shot) {
        Some(OneShot::Option(of)) => w[1..].iter().any(|a| of.contains(&a.as_str())),
        Some(OneShot::Word(of)) => first_arg(&w[1..]).is_some_and(|a| a == of),
        Some(OneShot::No) | None => false,
    }
}

/// `npx`/`bunx`/`pnpm|bun|yarn dlx` running an agent package still starts it outside herdr.
fn agent_pkg(w: &[String]) -> bool {
    let known = |pkg: Option<&String>| {
        pkg.is_some_and(|p| {
            let name = match p.rfind('@') {
                Some(i) if i > 0 => &p[..i],
                _ => p.as_str(),
            };
            program::all()
                .iter()
                .any(|p| p.commands.package == Some(name))
        })
    };
    match base(&w[0]) {
        "npx" | "bunx" | "pnpx" => known(first_arg(&w[1..])),
        "pnpm" | "bun" | "yarn" => {
            w.get(1).is_some_and(|s| s == "dlx") && known(first_arg(&w[2..]))
        }
        _ => false,
    }
}

/// The first word that is not an option.
fn first_arg(w: &[String]) -> Option<&String> {
    w.iter().find(|a| !a.starts_with('-'))
}

/// A command that starts an agent program outside herdr — one of `agents()` run for a session, or
/// an agent package via npx/bunx/dlx, wherever it hides. `herdr agent start` and the
/// admin forms pass, and so do one-shot runs from a caller that is itself in herdr.
pub(super) fn agent_start(line: &str, in_herdr: bool) -> Option<String> {
    scan_cmds(line, 0, false, &|w: &[String], _| {
        let program =
            agents().contains(&base(&w[0])) && !agent_admin(w) && !(in_herdr && agent_oneshot(w));
        (program || agent_pkg(w)).then(|| w.join(" "))
    })
}

pub(super) const HOOK_REFUSAL: &str = "agent-fleet: raw kill, pkill and killall are blocked for fleet agents. \
Use `agent-fleet kill <pid>...` (find pids with pgrep): it refuses agents, their panes and \
everything above them, your own ancestors and other agents' processes, and kills your own \
processes, the orphans `agent-fleet doctor` proved and the processes the watch reported hung, TERM then KILL. `kill -0` passes.";

pub(super) const UNMANAGED_REFUSAL: &str = "agent-fleet: every agent runs in herdr. Spawn one with \
`agent-fleet spawn <owner/repo>#<issue>`, or start it in a pane with \
`herdr agent start <name> --kind <program> --pane <pane>`. The read-only and admin forms \
(--version, --help, auth status, doctor, models, mcp list|get, update --check) pass, and so \
do one-shot `claude -p`, `codex exec`, `agy -p` and `cursor-agent -p` from an agent that is itself in herdr.";

pub(crate) const GROK_UNKNOWN_CALL: &str = "agent-fleet: this tool call is not one the fleet's \
guard can read, so it is refused. Tell your lead which command or tool it was.";

/// Grok Build's shell tool, by the names its own hook documentation gives it (2.0.25).
const GROK_SHELL: &[&str] = &["run_terminal_command", "run_terminal_cmd"];

/// Grok Build's tools that write or delete a file (2.0.25).
const GROK_WRITES: &[&str] = &["write", "search_replace", "Delete"];

/// Its tools that change no file and start nothing. A tool on neither list is refused.
/// `web_search` is asked at x.ai: what is opened there for an answer no guard sees. The page
/// tool, `web_fetch`, is left out on purpose.
const GROK_HARMLESS: &[&str] = &[
    "read_file",
    "list_dir",
    "grep",
    "glob",
    "todo_write",
    "search_tool",
    "web_search",
    "ask_user_question",
    "exit_plan_mode",
];

pub(crate) const AGY_UNKNOWN_CALL: &str = "agent-fleet: the fleet's guard cannot read this \
tool call, so it is refused.";

pub(crate) const GROK_PROTECTED: &str = "agent-fleet: this could change what guards this agent: \
a file tool may not write under a `.grok` folder, to Claude's `settings*.json` or over a whole \
folder, and a shell line may not name `.grok` or those settings.";

/// Grok's `PreToolUse` payload (`toolName`, `toolInput`) in the shape the guards read. `Err` is
/// the refusal: a call this cannot read, a command or input Grok cut short included, and a file
/// tool aimed at what guards the agent. `grok_home` is the host's `GROK_HOME`, when set.
pub(crate) fn from_grok(stdin: &str, grok_home: Option<&Path>) -> Result<String, &'static str> {
    let v: serde_json::Value = serde_json::from_str(stdin).map_err(|_| GROK_UNKNOWN_CALL)?;
    let tool = v["toolName"].as_str().ok_or(GROK_UNKNOWN_CALL)?;
    if v["toolInputTruncated"].as_bool() == Some(true) {
        return Err(GROK_UNKNOWN_CALL);
    }
    if GROK_HARMLESS.contains(&tool) {
        // A tool the guards do not look at.
        return Ok(serde_json::json!({ "tool_name": tool }).to_string());
    }
    if GROK_WRITES.contains(&tool) {
        let targets: Vec<&str> = v["toolInput"]
            .as_object()
            .ok_or(GROK_UNKNOWN_CALL)?
            .iter()
            .filter(|(k, _)| k.contains("path") || *k == "target_file")
            .map(|(_, p)| p.as_str().ok_or(GROK_UNKNOWN_CALL))
            .collect::<Result<_, _>>()?;
        if targets.is_empty() {
            return Err(GROK_UNKNOWN_CALL);
        }
        let cwd = v["cwd"].as_str().map(Path::new);
        if targets.iter().any(|t| guards_grok(t, cwd, grok_home)) {
            return Err(GROK_PROTECTED);
        }
        return Ok(serde_json::json!({ "tool_name": tool }).to_string());
    }
    if !GROK_SHELL.contains(&tool) {
        return Err(GROK_UNKNOWN_CALL);
    }
    let command = v["toolInput"]["command"]
        .as_str()
        .ok_or(GROK_UNKNOWN_CALL)?;
    // A text match: a glob or a built-up name gets past it, and the sandbox does not hold a
    // rename of `.grok` or a new file in it.
    let said = command.to_ascii_lowercase();
    if said.contains(".grok") || (said.contains(".claude") && said.contains("settings")) {
        return Err(GROK_PROTECTED);
    }
    Ok(serde_json::json!({
        "tool_name": "Bash",
        "tool_input": { "command": command },
        "cwd": v["cwd"],
    })
    .to_string())
}

/// Antigravity's tools that run a shell line or send keys to a running one, and the argument
/// that holds them.
const AGY_SHELL: [(&str, &str); 2] = [
    ("run_command", "CommandLine"),
    ("send_command_input", "Input"),
];

/// Antigravity's `PreToolUse` payload (`toolCall`) in the shape the guards read. `Ok(None)`: a
/// tool the guards do not look at. `Err` is the refusal: a call this cannot read, one with no
/// line in it, or a tool that sounds like a shell and is not known.
pub(crate) fn from_agy(stdin: &str) -> Result<Option<String>, &'static str> {
    let v: serde_json::Value = serde_json::from_str(stdin).map_err(|_| AGY_UNKNOWN_CALL)?;
    let tool = v["toolCall"]["name"].as_str().ok_or(AGY_UNKNOWN_CALL)?;
    let Some((_, key)) = AGY_SHELL.iter().find(|(name, _)| *name == tool) else {
        let low = tool.to_ascii_lowercase();
        let shell = ["command", "terminal", "shell", "exec"]
            .iter()
            .any(|w| low.contains(w));
        // `command_status` reads what a command printed.
        return if shell && low != "command_status" {
            Err(AGY_UNKNOWN_CALL)
        } else {
            Ok(None)
        };
    };
    let args = &v["toolCall"]["args"];
    let command = args[*key].as_str().ok_or(AGY_UNKNOWN_CALL)?;
    // Keys may be a bare Enter; a command line may not be empty.
    if command.trim().is_empty() && tool == "run_command" {
        return Err(AGY_UNKNOWN_CALL);
    }
    // `run_command` carries no folder of its own (seen on agy 1.6.5): the call's `cwd` is it.
    let cwd = v["cwd"].as_str();
    Ok(Some(
        serde_json::json!({
            "tool_name": "Bash",
            "tool_input": { "command": command },
            "cwd": cwd,
        })
        .to_string(),
    ))
}

/// A refusal as Antigravity reads one: JSON on stdout and exit 0. A hook of its that exits with
/// anything else is logged, and the call passes.
pub(crate) fn agy_deny(why: &str) -> String {
    serde_json::json!({ "decision": "deny", "reason": why }).to_string()
}

/// Whether writing `target` could change what guards a Grok agent. Both the path as written and
/// where its symlinks lead count, and what cannot be resolved counts too.
fn guards_grok(target: &str, cwd: Option<&Path>, grok_home: Option<&Path>) -> bool {
    let written = Path::new(target);
    let full = match cwd {
        _ if written.is_absolute() => written.to_path_buf(),
        Some(cwd) if cwd.is_absolute() => cwd.join(written),
        _ => return true,
    };
    let Some(real) = resolved(&full) else {
        return true;
    };
    let home = grok_home.and_then(resolved);
    real.is_dir()
        || home.is_some_and(|h| real.starts_with(h))
        || [&full, &real].into_iter().any(|p| names_a_guard(p))
}

fn names_a_guard(path: &Path) -> bool {
    let parts: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    parts.iter().any(|p| p == ".grok")
        || parts.last().is_some_and(|p| p == ".claude")
        || parts
            .windows(2)
            .any(|w| w[0] == ".claude" && w[1].starts_with("settings") && w[1].ends_with(".json"))
}

/// `path` with its symlinks followed, for a file that may not exist yet. `None` when that cannot
/// be said: a link that leads nowhere, or `..` after a folder that is not there.
pub(super) fn resolved(path: &Path) -> Option<PathBuf> {
    let mut there = path;
    while there.symlink_metadata().is_err() {
        there = there.parent()?;
    }
    let mut real = there.canonicalize().ok()?;
    for part in path.strip_prefix(there).ok()?.components() {
        match part {
            std::path::Component::Normal(p) => real.push(p),
            _ => return None,
        }
    }
    Some(real)
}

/// Ends this process with a refusal (exit 2) once the time `var` gives is over, whatever the
/// guard waits for. In the process itself: a Mac has no `timeout` program.
pub(crate) fn refuse_after(var: impl Fn(&str) -> Option<String>) {
    let Some(secs) = var(crate::program::start::HOOK_SECS).and_then(|s| s.parse().ok()) else {
        return;
    };
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(secs));
        eprintln!(
            "agent-fleet: the fleet's guard had no answer after {secs} s, so this call is refused. \
             Try it again"
        );
        std::process::exit(2);
    });
}

/// The PreToolUse hook for Claude Code, Codex and Devin CLI (same format): the tool call on stdin,
/// refused with exit 2 when it is a shell command running a raw kill or starting an agent
/// program outside herdr. Anything it cannot read passes.
pub fn hook(stdin: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(stdin).ok()?;
    // Claude Code's shell tool is `Bash`, Devin CLI's is `exec`; both put the line in `command`.
    if !matches!(v["tool_name"].as_str(), Some("Bash" | "exec")) {
        return None;
    }
    let line = v["tool_input"]["command"].as_str()?;
    if let Some(hit) = raw_kill(line) {
        return Some(format!("{HOOK_REFUSAL}\nBlocked: {hit}"));
    }
    if let Some(why) = super::mux_stop::refusal(line, &|k| std::env::var(k).ok()) {
        return Some(why);
    }
    let hit = agent_start(line, std::env::var("HERDR_ENV").is_ok_and(|v| v == "1"))?;
    Some(format!("{UNMANAGED_REFUSAL}\nBlocked: {hit}"))
}

/// A shell command that moves the branch or commit a checkout's HEAD is on: the directories
/// a `cd`/`pushd` or `git -C` aims it at (each relative to the one before it; empty means the
/// pane's own cwd), the bare word the refusal hinges on when one does, and the argv as written.
#[derive(Debug, PartialEq)]
pub(super) struct CheckoutMove {
    pub dir: Vec<String>,
    /// A `checkout`'s or `reset`'s first bare word: a ref to move to — or a pathspec, when it
    /// names a path that exists under the target dir.
    pub word: Option<String>,
    pub cmd: String,
}

/// A path the hook can resolve as written: no `~` expansion, no `$VAR`.
fn literal(d: &str) -> bool {
    !d.starts_with('~') && !d.contains('$')
}

/// Every command in a shell line that moves a checkout's HEAD — `git checkout <ref>` (but not
/// `git checkout [--] <path>` or `git checkout <ref> -- <path>`), `git checkout -b/-B`,
/// `git switch`, `gh pr checkout`, `git reset <ref>` or `git rebase` (its recovery flags
/// pass) — wherever `scan_cmds` finds it. One sent to another machine (`ssh <host> …`) moves
/// no local checkout. A `cd`/`pushd` to a literal dir retargets what follows it; a move whose
/// repository is redirected (`GIT_DIR` on the command) or whose target is not
/// knowable (`cd`, `cd -`, a `~` or `$` form, `popd`) passes.
pub(super) fn checkout_moves(line: &str) -> Vec<CheckoutMove> {
    moves_of(&steps(line, None), false)
}

/// The moves of `line` once more, for a line `checkout_moves` has one in: of each reading by
/// itself, and of all joined but without a `cd` that comes after the move in the text. A line none
/// of these refuses was refused only for a folder it went to later (#2959). `None`: the text does
/// not say what comes later.
fn checkout_moves_in_order(line: &str) -> Option<Vec<CheckoutMove>> {
    // With no comment there is one reading, in the order of the text.
    if !line.contains('#') || runs_again(line) || quotes_inside(line) {
        return None;
    }
    let joined = steps(line, None);
    if joined.iter().any(|(at, _)| at.unclear) {
        return None;
    }
    // `sh -c 'cd …'` moves only what is in there with it.
    let left_behind = |cd: &Place| {
        let (_, within) = cd.at.split_last().expect("a place in the line");
        let goes_on = |at: &Place| at.at.starts_with(within);
        !joined
            .iter()
            .all(|(at, step)| !matches!(step, Step::Move(_)) || goes_on(at))
    };
    let doubtful = may_not_move(line)
        || joined
            .iter()
            .any(|(at, step)| matches!(step, Step::Cd(_)) && left_behind(at));
    if doubtful && joined.len() > 100 {
        return None;
    }
    let mut found = moves_of(&joined, true);
    if doubtful {
        found.extend(moves_on_the_way(&joined));
    }
    for how in [Hash::Known, Hash::Comment, Hash::Word] {
        let steps = steps(line, Some(how));
        found.extend(moves_of(&steps, false));
        if doubtful {
            found.extend(moves_on_the_way(&steps));
        }
    }
    Some(found)
}

/// Whether `line` may have quotes inside a quote, as `"$(echo "a")"` has: the readings end the
/// outer one there, so none of them may have a command that follows. Broad, as `runs_again`.
fn quotes_inside(line: &str) -> bool {
    line.contains('"') && (line.contains("$(") || line.contains('`'))
}

/// Whether a `cd` in `line` may not run, or not in the shell that goes on: in a subshell, a pipe,
/// the background, or on a condition. Broad, as `runs_again`.
fn may_not_move(line: &str) -> bool {
    let conditional = |w: &str| matches!(w, "if" | "then" | "else" | "elif" | "case");
    let mut after = line.split("&&").skip(1).map(str::trim_start);
    line.contains(['(', '`', '|'])
        || line.replace("&&", "").contains('&')
        || after.any(|a| !a.starts_with("git ") && !a.starts_with("gh "))
        || line
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(conditional)
}

/// The moves among `steps`, each in every folder the line was in before it: for a `cd` that may
/// not have moved it.
fn moves_on_the_way(steps: &[(Place, Step)]) -> Vec<CheckoutMove> {
    let mut found = Vec::new();
    for (i, (at, step)) in steps.iter().enumerate() {
        let Step::Move(mv) = step else { continue };
        let mut dir = Vec::new();
        let mut add = |dir: &[String]| {
            found.push(CheckoutMove {
                dir: dir.iter().chain(&mv.dir).cloned().collect(),
                word: mv.word.clone(),
                cmd: mv.cmd.clone(),
            });
        };
        add(&dir);
        for (from, step) in &steps[..i] {
            if let Step::Cd(d) = step
                && from.at < at.at
            {
                dir.push(d.clone());
                add(&dir);
            }
        }
    }
    found
}

/// Whether `line` may run a part of its text twice, or later than what follows it. Broad: the word
/// counts wherever it stands, in a comment too.
fn runs_again(line: &str) -> bool {
    const WORDS: &[&str] = &[
        "for",
        "foreach",
        "while",
        "until",
        "select",
        "repeat",
        "function",
        "trap",
        "alias",
        "eval",
        "source",
        ".",
        "coproc",
        "sched",
        "mapfile",
        "readarray",
        "PROMPT_COMMAND",
    ];
    let text = line.replace("\\\n", "");
    let apart = |c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'));
    // `f() {`, `f ( ) {`.
    let function = || {
        text.split('(')
            .skip(1)
            .any(|after| after.trim_start().starts_with(')'))
    };
    text.split(apart).any(|w| WORDS.contains(&w))
        || function()
        // `e\val`, `"eval"`.
        || walk(&text, 0, Within::default(), None, &Place::default(), &mut |_, _, w, _| {
            WORDS.contains(&w[0].as_str()).then_some(())
        })
        .is_some()
}

/// What a command of a line means for the checkout it stands in.
enum Step {
    Cd(String),
    /// Off to a folder the hook cannot tell.
    Lost,
    Move(CheckoutMove),
}

fn steps(line: &str, how: Option<Hash>) -> Vec<(Place, Step)> {
    let mut steps = Vec::new();
    walk(
        line,
        0,
        Within::default(),
        how,
        &Place::default(),
        &mut |place, assigns, w, under| {
            if under.remote {
                return None;
            }
            let step = match base(&w[0]) {
                "cd" | "pushd" if w.len() == 2 && !w[1].starts_with('-') && literal(&w[1]) => {
                    Some(Step::Cd(w[1].clone()))
                }
                "cd" | "pushd" | "popd" => Some(Step::Lost),
                _ => head_move(w)
                    .filter(|_| !assigns.iter().any(|a| a.starts_with("GIT_DIR=")))
                    .map(Step::Move),
            };
            steps.extend(step.map(|s| (place.clone(), s)));
            None::<()>
        },
    );
    steps
}

/// The moves among `steps`, each in the folder the steps before it lead to; `in_order`: only those
/// that come before it in the line too.
fn moves_of(steps: &[(Place, Step)], in_order: bool) -> Vec<CheckoutMove> {
    let mut found = Vec::new();
    for (i, (at, step)) in steps.iter().enumerate() {
        let Step::Move(mv) = step else { continue };
        let mut dir = Vec::new();
        let mut lost = false;
        for (from, step) in &steps[..i] {
            if !at.at.starts_with(&from.env) || (in_order && from.at >= at.at) {
                continue;
            }
            match step {
                Step::Cd(d) => dir.push(d.clone()),
                Step::Lost => lost = true,
                Step::Move(_) => {}
            }
        }
        if !lost {
            dir.extend(mv.dir.iter().cloned());
            found.push(CheckoutMove {
                dir,
                word: mv.word.clone(),
                cmd: mv.cmd.clone(),
            });
        }
    }
    found
}

/// The HEAD move one stripped argv runs, or `None` for a command that leaves HEAD alone —
/// including one whose repository the argv redirects with `--git-dir`: where it aims is not
/// cheaply knowable, so it passes. (A `GIT_DIR` assignment is checked in `checkout_moves`;
/// `--work-tree` and `GIT_WORK_TREE` name only where files land, so they stay guarded.)
/// git's own options sit before the subcommand; `-C` names where it runs.
fn head_move(w: &[String]) -> Option<CheckoutMove> {
    match base(&w[0]) {
        "gh" => {
            let mut i = 1;
            while let Some(a) = w.get(i) {
                match a.as_str() {
                    "-R" | "--repo" => i += 2,
                    a if a.starts_with('-') => i += 1,
                    _ => break,
                }
            }
            matches!(
                (
                    w.get(i).map(String::as_str),
                    w.get(i + 1).map(String::as_str)
                ),
                (Some("pr"), Some("checkout"))
            )
            .then(|| CheckoutMove {
                dir: Vec::new(),
                word: None,
                cmd: w.join(" "),
            })
        }
        "git" => {
            let mut dir = Vec::new();
            let mut i = 1;
            while let Some(a) = w.get(i) {
                match a.as_str() {
                    "-C" => {
                        dir.push(w.get(i + 1)?.clone());
                        i += 2;
                    }
                    "--git-dir" => return None,
                    a if a.starts_with("--git-dir=") => return None,
                    "-c" | "--work-tree" | "--namespace" | "--exec-path" => i += 2,
                    _ if a.starts_with('-') => i += 1,
                    _ => break,
                }
            }
            let sub = w.get(i)?;
            let (moves, word) = match sub.as_str() {
                "switch" => (true, None),
                // `--abort` and its kin recover or read a rebase; the rest move HEAD.
                "rebase" => (
                    !w[i + 1..].iter().any(|a| {
                        matches!(
                            a.as_str(),
                            "--abort"
                                | "--continue"
                                | "--skip"
                                | "--quit"
                                | "--edit-todo"
                                | "--show-current-patch"
                        )
                    }),
                    None,
                ),
                // Words before `--` are flags or a ref: a switching flag always moves HEAD,
                // and a bare word does too — unless a `--` follows and makes it the tree-ish
                // of a pathspec restore. What follows `--` never moves it.
                "checkout" => {
                    let rest = &w[i + 1..];
                    let boundary = rest.iter().position(|a| a == "--").unwrap_or(rest.len());
                    let mut mv = (false, None);
                    let mut j = 0;
                    while j < boundary {
                        match rest[j].as_str() {
                            "-b" | "-B" | "-d" | "--detach" | "--orphan" | "-" => {
                                mv = (true, None);
                                break;
                            }
                            a if a.starts_with("-b") || a.starts_with("-B") => {
                                mv = (true, None);
                                break;
                            }
                            "--conflict" | "--pathspec-from-file" => j += 1,
                            a if !a.starts_with('-') => {
                                mv = (boundary == rest.len(), Some(a.to_string()));
                                break;
                            }
                            _ => {}
                        }
                        j += 1;
                    }
                    mv
                }
                // `git reset <commit>` moves the tip, with or without a mode; `HEAD`/`@`
                // reset to where it already is, and a `--` makes the whole form pathspecs.
                "reset" => {
                    let rest = &w[i + 1..];
                    let boundary = rest.iter().position(|a| a == "--").unwrap_or(rest.len());
                    if boundary < rest.len() {
                        (false, None)
                    } else {
                        match rest
                            .iter()
                            .find(|a| !a.starts_with('-'))
                            .map(String::as_str)
                        {
                            None | Some("HEAD") | Some("@") => (false, None),
                            Some(a) => (true, Some(a.to_string())),
                        }
                    }
                }
                _ => (false, None),
            };
            moves.then(|| CheckoutMove {
                dir,
                word,
                cmd: w.join(" "),
            })
        }
        _ => None,
    }
}

/// `dir`'s enclosing checkout is a repository's own: the first `.git` walking up is a directory,
/// where a linked worktree's is a file.
fn main_checkout(dir: &std::path::Path) -> bool {
    dir.ancestors()
        .find_map(|d| std::fs::metadata(d.join(".git")).ok())
        .is_some_and(|m| m.is_dir())
}

pub(super) const CHECKOUT_REFUSAL: &str = "agent-fleet: a pane in the repository's own checkout never \
moves its HEAD — the deployed binary and every in-place agent share it. Work in a worktree \
(`git worktree add`, or `agent-fleet spawn` one) or read the change with `gh pr diff` — \
`git checkout -- <path>` and the reads pass.";

/// Whether the pane the hook runs in is an agent's, decided as `herdr_hook` decides a
/// target's holder: herdr answers `agent.get` for the caller's own pane (`HERDR_PANE_ID` on
/// `HERDR_SOCKET_PATH`'s session) with a running agent — a pane it names none for, or will
/// not answer for, is a shell and passes. The answer does not tell a fleet agent from one a
/// person started by hand; both are guarded. With no socket the marks `spawn` gave an Orca
/// pane decide (`AGENT_FLEET_AGENT` and `AGENT_FLEET_INSTANCE`, both).
async fn agent_pane_env(env: &impl Fn(&str) -> Option<String>) -> bool {
    // The coordinator's chat is an agent's shell with no pane (#2227), and so is a chat that is
    // nobody for its pane's mark (#2193).
    if crate::seat::noted_chat().is_some() || crate::seat::marked() {
        return true;
    }
    if let (Some(sock), Some(pane)) = (env("HERDR_SOCKET_PATH"), env("HERDR_PANE_ID")) {
        return pane_is_agents(&std::path::PathBuf::from(sock), &pane).await;
    }
    env("AGENT_FLEET_AGENT").is_some() && env("AGENT_FLEET_INSTANCE").is_some()
}

/// Whether herdr at `sock` says a running agent holds `pane` — a second to answer, no hub.
async fn pane_is_agents(sock: &std::path::Path, pane: &str) -> bool {
    let mux = crate::mux::Mux::herdr(sock.to_path_buf());
    let call = crate::mux::herdr_call(&mux, "agent.get", serde_json::json!({ "target": pane }));
    let Ok(Ok(got)) = tokio::time::timeout(std::time::Duration::from_secs(1), call).await else {
        return false;
    };
    crate::mux::running_agent(&got).is_some()
}

/// The first `Bash`/`exec` `command` in the payload that would move the HEAD of a
/// repository's own checkout — the payload's `cwd`, else the hook's own, folded with the
/// line's literal `cd`/`pushd` and `git -C` dirs. Pure: no pane check, no socket — a dir
/// that does not exist or cannot be spelled out, a bare word naming `.`/`..` or an existing
/// file (a pathspec, not a ref), a linked worktree's `.git` (a file), and anything the guard
/// cannot read pass.
fn main_checkout_move(stdin: &str) -> Option<CheckoutMove> {
    let v: serde_json::Value = serde_json::from_str(stdin).ok()?;
    if !matches!(v["tool_name"].as_str(), Some("Bash" | "exec")) {
        return None;
    }
    let cwd: std::path::PathBuf = v["cwd"]
        .as_str()
        .map(Into::into)
        .or_else(|| std::env::current_dir().ok())?;
    let line = v["tool_input"]["command"].as_str()?;
    let in_main = |mv: &CheckoutMove| {
        let mut d = cwd.clone();
        for c in &mv.dir {
            if !literal(c) {
                return false;
            }
            d = d.join(c);
        }
        if !d.exists() {
            return false;
        }
        if mv
            .word
            .as_deref()
            .is_some_and(|w| matches!(w, "." | "..") || d.join(w).is_file())
        {
            return false;
        }
        main_checkout(&d)
    };
    let hit = checkout_moves(line).into_iter().find(in_main)?;
    checkout_moves_in_order(line)
        .is_none_or(|moves| moves.iter().any(in_main))
        .then_some(hit)
}

/// The `hook bash` shared-checkout guard: a `command` that moves the HEAD of the repository's
/// own checkout — refused (the message names the worktree and `gh pr diff` way) when the
/// caller's pane holds an agent (`agent_pane_env`). The pure part runs first, so a line with
/// no move asks herdr nothing.
pub async fn checkout_guard(stdin: &str) -> Option<String> {
    checkout_guard_env(stdin, &|k| std::env::var(k).ok()).await
}

async fn checkout_guard_env(stdin: &str, env: &impl Fn(&str) -> Option<String>) -> Option<String> {
    let mv = main_checkout_move(stdin)?;
    agent_pane_env(env)
        .await
        .then(|| format!("{CHECKOUT_REFUSAL}\nBlocked: {}", mv.cmd))
}

/// A herdr command that types into a pane: `pane send-text|send-keys|run` or
/// `agent prompt|send-keys`, with its `--session` and target as written, and its argv joined.
#[derive(Debug, PartialEq)]
pub(crate) struct HerdrWrite {
    pub session: Option<String>,
    pub target: String,
    pub cmd: String,
}

/// Every herdr write in a shell line, in order, wherever it hides (as `raw_kill` finds kills).
/// A write to `--current` is the caller's own pane, and one sent to another machine
/// (`--machine`, `--remote`, `ssh <host> herdr …`) is out of this hook's reach: both pass.
pub(super) fn herdr_writes(line: &str) -> Vec<HerdrWrite> {
    let found = std::cell::RefCell::new(Vec::new());
    scan_cmds(line, 0, false, &|w: &[String], remote| {
        if let Some(hit) = (!remote).then(|| herdr_argv(w)).flatten() {
            found.borrow_mut().push(hit);
        }
        None::<()>
    });
    found.into_inner()
}

/// The keys `send-keys` may press in another agent's pane: they repair its input, typing nothing.
const REPAIR_KEYS: &[&str] = &[
    "enter",
    "return",
    "esc",
    "escape",
    "tab",
    "backspace",
    "up",
    "down",
    "left",
    "right",
];

fn herdr_argv(w: &[String]) -> Option<HerdrWrite> {
    if base(&w[0]) != "herdr" {
        return None;
    }
    let mut session = None;
    let mut i = 1;
    while let Some(a) = w.get(i).filter(|a| a.starts_with('-')) {
        if let Some(v) = a.strip_prefix("--session=") {
            session = Some(v.to_string());
        } else if a == "--session" {
            session = w.get(i + 1).cloned();
            i += 1;
        } else if a.starts_with("--machine") || a.starts_with("--remote") {
            return None;
        }
        i += 1;
    }
    let verb = (w.get(i)?.as_str(), w.get(i + 1)?.as_str());
    if !crate::short_cmd::herdr_types(verb.0, verb.1) {
        return None;
    }
    // herdr takes these global options after the verb too: `pane send-text p1 x --session s1`.
    let mut tail = Vec::new();
    let mut it = w[i + 2..].iter();
    while let Some(a) = it.next() {
        if let Some(v) = a.strip_prefix("--session=") {
            session = Some(v.to_string());
        } else if a == "--session" {
            session = it.next().cloned();
        } else if a.starts_with("--machine") || a.starts_with("--remote") {
            return None;
        } else {
            tail.push(a);
        }
    }
    let mut rest = tail.into_iter();
    let target = loop {
        let a = rest.next()?;
        match a.as_str() {
            "--current" => return None,
            // The options of these verbs that take a value.
            "--timeout" | "--until" => {
                rest.next();
            }
            _ if !a.starts_with('-') => break a.clone(),
            _ => {}
        }
    };
    // Repairing a terminal's input (a queued message's Enter, a stray dialog's Esc) sends keys
    // and no text: it passes.
    let mut keys = rest.filter(|a| !a.starts_with('-')).peekable();
    if verb.1 == "send-keys"
        && keys.peek().is_some()
        && keys.all(|k| REPAIR_KEYS.contains(&k.to_ascii_lowercase().as_str()))
    {
        return None;
    }
    Some(HerdrWrite {
        session,
        target,
        cmd: w.join(" "),
    })
}

/// The socket of herdr session `target`, from the caller's own: the default session's sits at
/// `<root>/herdr.sock`, a named one's at `<root>/sessions/<name>/herdr.sock`.
pub(crate) fn session_socket(
    own: &std::path::Path,
    own_session: &str,
    target: &str,
) -> Option<std::path::PathBuf> {
    if target == own_session {
        return Some(own.to_path_buf());
    }
    let dir = own.parent()?;
    let root = if own_session == "default" {
        dir
    } else {
        dir.parent()?.parent()?
    };
    Some(if target == "default" {
        root.join("herdr.sock")
    } else {
        root.join("sessions").join(target).join("herdr.sock")
    })
}

/// The agent and pane `w` would type into, from herdr's `agent.get` answer for its target, when
/// that pane is not the caller's own (`me`: its session and pane). A pane no agent holds passes.
pub(super) fn pane_holder(
    me: Option<(&str, &str)>,
    w: &HerdrWrite,
    got: &serde_json::Value,
) -> Option<(String, String)> {
    let a = crate::mux::running_agent(got)?;
    let pane = a["pane_id"].as_str()?;
    let mine = me.is_some_and(|(session, own)| {
        own == pane && w.session.as_deref().is_none_or(|s| s == session)
    });
    (!mine).then(|| {
        (
            a["name"].as_str().unwrap_or("<agent>").to_string(),
            pane.to_string(),
        )
    })
}

pub fn pane_refusal(w: &HerdrWrite, agent: &str, pane: &str) -> String {
    format!(
        "agent-fleet: typing into another agent's pane is blocked. Tell it instead: \
`agent-fleet tell {agent} TYPE ref \"…\"` (queued, rung on its doorbell and acked when read). \
Your own pane (`--current`) passes, and so does `send-keys` of named keys only, to repair its \
input (`herdr agent send-keys {agent} enter`: {}); a spawn's first prompt comes from the host.\n\
Blocked: {} (agent {agent} holds pane {pane})",
        REPAIR_KEYS.join(" "),
        w.cmd
    )
}

/// The `pane.refused` record: the herdr verb and the pane, nothing of what would have been
/// typed (#2663), which can be a person's words.
pub(crate) fn pane_refused(
    host: String,
    pane: String,
    agent: String,
    w: &HerdrWrite,
) -> crate::event::PaneRefused {
    crate::event::PaneRefused {
        host,
        pane,
        agent,
        command: crate::short_cmd::ShortCmd::of(&w.cmd),
    }
}

/// The herdr half of `hook bash`: the first write in the line into a pane another agent holds,
/// as herdr answers `agent.get` (`--session <name>` asks that session's socket). The caller's
/// own session is `agent_id::session_here`'s. No socket, no answer, or no agent there: the write
/// passes; every lookup together gets a second.
pub async fn herdr_hook(stdin: &str) -> Option<(HerdrWrite, String, String)> {
    let v: serde_json::Value = serde_json::from_str(stdin).ok()?;
    if !matches!(v["tool_name"].as_str(), Some("Bash" | "exec")) {
        return None;
    }
    let writes = herdr_writes(v["tool_input"]["command"].as_str()?);
    if writes.is_empty() {
        return None;
    }
    let env = |k: &str| std::env::var(k).ok();
    let sock = std::path::PathBuf::from(env("HERDR_SOCKET_PATH")?);
    let session = crate::agent_id::session_here(env)?;
    let pane = env("HERDR_PANE_ID");
    let me = pane.as_deref().map(|p| (session.as_str(), p));
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        for w in writes {
            let target = w.session.as_deref().unwrap_or(&session);
            let Some(sock) = session_socket(&sock, &session, target) else {
                continue;
            };
            let params = serde_json::json!({ "target": w.target });
            let Ok(got) =
                crate::mux::herdr_call(&crate::mux::Mux::herdr(sock), "agent.get", params).await
            else {
                continue;
            };
            if let Some((agent, pane)) = pane_holder(me, &w, &got) {
                return Some((w, agent, pane));
            }
        }
        None
    })
    .await
    .ok()?
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::json;

    /// The ways a command line stands behind one of ours; each runs the words after it.
    pub(in crate::kill) fn behind_ours() -> Vec<String> {
        let mut ways: Vec<String> = [
            "agent-fleet run --heavy",
            "agent-fleet run --heavy --",
            "agent-fleet run --detach",
            "agent-fleet run --heavy --detach --",
            "/usr/local/bin/agent-fleet run --detach --",
            "sudo -u me agent-fleet run --detach",
            "FOO=1 agent-fleet run --detach -- env BAR=1 nohup",
            "agent-fleet run --heavy -- agent-fleet run --detach",
            "agent-fleet run --detach -- agent-fleet --as x run --heavy -- timeout 5",
            "agent-fleet hook statusline --",
            "agent-fleet hook --as x statusline --line",
            "agent-fleet host-launch --user me --exe /usr/bin/env --",
            "agent-fleet host-launch --exe=/bin/agent-fleet -- run --detach --",
        ]
        .map(String::from)
        .into();
        for option in OWN_VALUED {
            ways.push(format!("agent-fleet {option} x run --detach"));
            ways.push(format!("agent-fleet {option}=x run --heavy --"));
            ways.push(format!("agent-fleet run {option} x --detach --"));
        }
        ways
    }

    /// `run` as `line` for a shell behind a command of ours, and that command in a shell.
    pub(in crate::kill) fn each_way(run: &str) -> Vec<String> {
        let ways = behind_ours().into_iter();
        ways.flat_map(|way| {
            [
                format!("{way} {run}"),
                format!("{way} sh -c '{run}'"),
                format!("bash -lc '{way} {run}'"),
                format!("cd sub && {way} {run} && ls"),
            ]
        })
        .collect()
    }

    #[test]
    fn every_guard_reads_the_words_behind_a_command_of_ours() {
        let refused = |line: &str| {
            let call = json!({ "tool_name": "Bash", "tool_input": { "command": line } });
            hook(&call.to_string())
        };
        for run in ["kill 1", "pkill -f x", "/usr/bin/killall x"] {
            for line in each_way(run) {
                let why = refused(&line).unwrap_or_else(|| panic!("{line}"));
                assert!(why.contains(HOOK_REFUSAL), "{line}: {why}");
            }
        }
        for line in each_way("claude --resume") {
            assert!(agent_start(&line, true).is_some(), "{line}");
        }
        for line in each_way("herdr pane send-text p1 x") {
            assert_eq!(herdr_writes(&line).len(), 1, "{line}");
        }
        for line in each_way("herdr server stop") {
            assert!(refused(&line).is_some(), "{line}");
        }
        for line in each_way("git switch x") {
            assert_eq!(checkout_moves(&line).len(), 1, "{line}");
        }
        for run in ["cargo test", "bun run dev", "kill -0 1", "claude --version"] {
            for line in each_way(run) {
                assert_eq!(refused(&line), None, "{line}");
            }
        }
    }

    #[test]
    fn words_that_a_command_of_ours_does_not_run_are_text() {
        for line in [
            "agent-fleet tell x INFO - pkill it",
            "agent-fleet tell x INFO - \"run pkill x\"",
            "agent-fleet tell x INFO run kill 1",
            "agent-fleet --as run tell x INFO - kill 1",
            "agent-fleet broadcast INFO - kill 1",
            "agent-fleet ask t \"which?\" --run 'kill 1'",
            "agent-fleet hook signal kill 1",
            "agent-fleet dev test unit kill",
            "agent-fleet dev up kill",
            "agent-fleet host-install --user me -- --repo kill",
            "agent-fleet kill 1",
            "agent-fleet run --heavy --list",
            "agent-fleet run",
            "agent-fleet",
            "echo agent-fleet run kill 1",
        ] {
            assert_eq!(raw_kill(line), None, "{line}");
        }
    }

    /// What runs behind a command of ours is a process of its own: its `cd` moves nothing after it.
    #[test]
    fn a_cd_behind_a_command_of_ours_moves_nothing_that_follows() {
        for way in behind_ours() {
            for cd in ["cd /x", "cd -", "sh -c 'cd /x'", "sh -c 'cd -'"] {
                let line = format!("{way} {cd}; git switch x");
                let moves = checkout_moves(&line);
                assert_eq!(moves.len(), 1, "{line}");
                assert!(moves[0].dir.is_empty(), "{line}: {moves:?}");
            }
            let inside = checkout_moves(&format!("{way} sh -c 'cd /x && git switch x'"));
            assert_eq!(inside[0].dir, ["/x"], "{way}");
        }
    }

    /// The reader knows our command line by heart: a new option with a value, or a new command
    /// that takes the rest of the line, has to be told to [`behind_own`], or be listed here as one
    /// that runs none of its words.
    #[test]
    fn the_reader_knows_every_command_of_ours_that_takes_a_command_line() {
        fn trailing(c: &clap::Command, path: &str, out: &mut Vec<String>) {
            for sub in c.get_subcommands() {
                let path = format!("{path} {}", sub.get_name());
                let takes = |a: &clap::Arg| a.is_trailing_var_arg_set() || a.is_last_set();
                if sub.get_arguments().any(takes) {
                    out.push(path.trim_start().to_string());
                }
                trailing(sub, &path, out);
            }
        }
        let cli = crate::cli::Cli::command();
        // Short ones too: the reader knows none that takes a value.
        let valued = |c: &clap::Command| -> Vec<String> {
            let takes = |a: &&clap::Arg| a.get_action().takes_values() && !a.is_positional();
            let name = |a: &clap::Arg| match (a.get_short(), a.get_long()) {
                (None, Some(long)) => format!("--{long}"),
                (short, long) => format!("-{short:?} --{long:?}"),
            };
            c.get_arguments().filter(takes).map(name).collect()
        };
        assert_eq!(valued(&cli), OWN_VALUED);
        // An option of these themselves with a value: its value would be read as the program.
        for path in [&["run"][..], &["hook"], &["hook", "statusline"]] {
            let own = path
                .iter()
                .fold(&cli, |c, name| c.find_subcommand(name).unwrap());
            assert_eq!(valued(own), [""; 0], "{path:?}: tell `behind_own`");
        }
        let mut found = Vec::new();
        trailing(&cli, "", &mut found);
        let (read, text): (Vec<String>, Vec<String>) = found.into_iter().partition(|path| {
            let line = format!("agent-fleet {path} --exe kill -- kill 1");
            raw_kill(&line).is_some()
        });
        assert_eq!(read, ["host-launch", "run", "hook statusline"]);
        assert_eq!(
            text,
            [
                "host-install",
                "dev up",
                "dev restart",
                "dev test",
                "hook signal",
                "hook answered",
                "hook look",
                "hook brief",
                "hook mail",
                "hook unread",
                "tell",
                "broadcast",
            ]
        );
    }

    #[test]
    fn raw_kills_are_found_where_they_hide() {
        for line in [
            "kill -9 $PP $P",
            "kill 123",
            "pkill -f metro",
            "/usr/bin/killall node",
            "cd /x && kill $(cat pid)",
            "pgrep -f expo | xargs kill",
            "pgrep -f expo | xargs -r kill -TERM",
            "sudo -n kill 1",
            "FOO=1 timeout 5 kill 3",
            "sh -c 'kill 5'",
            "bash -lc \"pkill node\"",
            "eval kill 4",
            "find /proc -name x -exec kill {} \\;",
            "ssh box 'kill -9 123'",
            "ssh -o BatchMode=yes box pkill -f server",
            "if true; then kill 1; fi",
            "echo $(kill 2)",
            "(kill 3)",
        ] {
            assert!(raw_kill(line).is_some(), "missed: {line}");
        }
        for line in [
            "kill -0 123",
            "kill -l",
            "agent-fleet kill 123",
            "git commit -m 'kill the flaky test'",
            "echo kill",
            "rg -n 'pkill' scripts/",
            "pgrep -fl metro",
            "ssh box 'pgrep -f server'",
            "cargo test kill",
            "ls skill/",
        ] {
            assert_eq!(raw_kill(line), None, "false alarm: {line}");
        }
    }

    #[test]
    fn an_agent_started_outside_herdr_is_blocked() {
        for line in [
            "claude",
            "claude -p 'fix it'",
            "devin -p 'do x'",
            "codex exec 'y'",
            "/usr/local/bin/claude -p x",
            "nohup devin -p x &",
            "bash -c \"claude -p x\"",
            "sudo claude",
            "timeout 10 codex exec go",
            "agy -p x",
            "FOO=1 claude -p x",
            "eval claude -p x",
            "echo hi | xargs devin -p",
            "claude --dangerously-skip-permissions",
            "claude mcp serve",
            "timeout 10s claude",
            "sudo -u bob claude",
            "env -u FOO claude",
            "exec -a x devin -p y",
            "npx @anthropic-ai/claude-code",
            "npx -y @anthropic-ai/claude-code@2",
            "bunx @openai/codex exec go",
            "pnpm dlx @anthropic-ai/claude-code",
            "yarn dlx @openai/codex",
            "timeout -k 2 30s claude",
        ] {
            assert!(agent_start(line, false).is_some(), "{line}");
        }
        for line in [
            "claude --version",
            "claude -V",
            "claude version",
            "claude --help",
            "claude -h",
            "claude help",
            "claude auth status",
            "claude doctor",
            "claude doctor extra",
            "claude models",
            "claude mcp list",
            "claude mcp get srv",
            "codex update --check",
            "herdr agent start a --kind claude --pane p1",
            "echo claude",
            "cat claude.md",
            "git commit -m 'the claude fix'",
            "kill -0 1",
            "claude -v",
            "command -v claude",
            "command -V codex",
            "FOO=1 command -v devin",
            "npx cowsay hi",
            "pnpm dlx prettier x",
            "cat > /tmp/f <<'EOF'\nclaude -p x\nEOF\necho done",
            "echo a << b",
        ] {
            assert_eq!(agent_start(line, false), None, "{line}");
        }
    }

    #[test]
    fn a_one_shot_passes_only_from_inside_herdr() {
        for line in [
            "claude -p 'review this'",
            "claude --model opus --print x",
            "codex exec 'audit'",
            "timeout 300 codex exec x",
            "agy --print audit",
            "agy --prompt audit",
            "agy -p audit",
        ] {
            assert_eq!(agent_start(line, true), None, "{line}");
            assert!(agent_start(line, false).is_some(), "{line}");
        }
        for line in [
            "devin -p x",
            "claude",
            "codex",
            "agy",
            "agy -m x",
            "claude --resume",
        ] {
            assert!(agent_start(line, true).is_some(), "{line}");
        }
    }

    #[test]
    fn the_hook_blocks_bare_agent_programs_too() {
        let call = |cmd: &str| {
            hook(
                &serde_json::json!({ "tool_name": "Bash", "tool_input": { "command": cmd } })
                    .to_string(),
            )
        };
        let refused = call("devin -p 'go'").unwrap();
        assert!(refused.contains("every agent runs in herdr"), "{refused}");
        assert!(refused.contains("agent-fleet spawn"), "{refused}");
        assert!(call("claude --version").is_none());
        assert!(call("herdr agent start a --kind devin --pane p1").is_none());
        // a raw kill still wins over an agent line in the same command
        assert!(call("kill 9; claude -p x").unwrap().contains("raw kill"));
    }

    #[test]
    fn the_hook_blocks_only_bash_raw_kills() {
        let call = |tool: &str, cmd: &str| {
            hook(
                &serde_json::json!({"tool_name": tool, "tool_input": {"command": cmd}}).to_string(),
            )
        };
        assert!(
            call("Bash", "kill -9 1")
                .unwrap()
                .contains("agent-fleet kill")
        );
        assert_eq!(call("Bash", "agent-fleet kill 1"), None);
        assert_eq!(call("Read", "kill -9 1"), None);
        assert_eq!(hook("not json"), None);
    }

    /// The guard is a hook: one that runs out of time lets the call pass (#2936). `f` runs
    /// beside the test, so one that never ends fails it.
    fn within(secs: u64, f: impl FnOnce() + Send + 'static) {
        let (done, ended) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            f();
            done.send(()).unwrap();
        });
        ended
            .recv_timeout(std::time::Duration::from_secs(secs))
            .expect("the guard did not end, or failed");
    }

    #[test]
    fn the_reader_ends_on_every_beginning_of_a_line() {
        within(20, || {
            for line in [
                "echo $((1<<2)); ls",
                "echo $(( 1 << 2 )) && ((n<<=1)); ls",
                "let n=1<<2; ls",
                "cat <<EOF > f\nit's a body\nEOF\nls",
                "cat <<-'A' <<\"B\"; ls\n\ta\n\tA\nb\nB\nls",
                "x=$(command cat <<\"EOF\"\n(a) `b` 'c\nEOF\n) <<< y",
                "git commit -m \"a << b\" && echo '<<EOF' <<\\EOF",
                "sh -c 'echo $((1<<2))' | find . -exec cat <<EOF {} \\;",
                "ls # don't <<EOF\necho ${#a} $# a#b '# x' # say \"hi\n# `y",
                "x=`date # it's` && echo \"a # b\" $'don\\'t' 'open",
                "[[ ${x:-${y%% #*}} =~ ( #|b) ]] && (( 1 + #v )) # don't",
            ] {
                for (end, _) in line.char_indices().chain([(line.len(), ' ')]) {
                    let part = &line[..end];
                    raw_kill(part);
                    agent_start(part, true);
                    checkout_moves(part);
                    herdr_writes(part);
                }
            }
        });
    }

    #[test]
    fn what_stands_around_a_here_document_is_judged() {
        within(20, || {
            for line in [
                "kill 1; cat <<EOF",
                "echo $((1<<2)); kill 1",
                "echo $((1<<2))\nkill 1\n2",
                "echo $((1 << 2))\nkill 1\n2",
                "((n<<=1))\nkill 1\n=1",
                "cat <<EOF; kill 1\nbody\nEOF",
                "cat <<EOF\nbody\nEOF\nkill 1",
                "cat <<-EOF\n\tbody\n\tEOF\nkill 1",
                "cat <<'EOF'\nbody\nEOF\nkill 1",
                "cat <<\"EOF\"\nbody\nEOF\nkill 1",
                "cat <<< word\nkill 1",
                "echo \"<<EOF\"\nkill 1",
                "echo '<<EOF'; kill 1",
                // Never closed: what may be its body may as well be commands.
                "let n=1<<2\nkill 1",
                "cat <<EOF\nkill 1",
                "cat <<A\na\nA\ncat <<B\nkill 1",
            ] {
                assert!(raw_kill(line).is_some(), "{line:?}");
            }
            for line in [
                "cat <<EOF\nkill 1\nEOF",
                "cat <<-EOF\n\tkill 1\n\tEOF",
                "cat <<'EOF' && ls\nkill 1\nEOF\nls",
                "cat <<A <<B\nkill 1\nA\nkill 1\nB",
            ] {
                assert_eq!(raw_kill(line), None, "{line:?}");
            }
        });
    }

    #[test]
    fn what_follows_a_comment_or_an_open_quote_is_judged() {
        within(20, || {
            for line in [
                "ls # plain\nkill 1",
                "ls # don't\nkill 1",
                "# don't\nkill 1",
                "ls # don't\nkill 1\n# it's",
                "ls # say \"hi\nkill 1",
                "ls # `x\nkill 1",
                "ls # <<EOF\nkill 1\nEOF",
                "ls;# don't\nkill 1",
                "(ls) && # don't\nkill 1",
                "x=`date # it's`; kill 1",
                "cat <<EOF # it's\nbody\nEOF\nkill 1",
                // No comment: the line goes on.
                "echo a#b; kill 1",
                "echo $# ${#a}; kill 1",
                "echo \\# x; kill 1",
                "echo '# x'; kill 1",
                "echo \"a # b\"; kill 1",
                "echo \\ # x; kill 1",
                // Never closed: what follows may as well be commands.
                "echo 'x\nkill 1",
                "echo \"x\nkill 1",
                "echo a#don't\nkill 1",
                "echo 'a \"b; kill 1",
                // Where the shells see no comment, a `#` after a space hides nothing.
                "echo ${v/ #/x}; kill 1",
                "echo ${v:- # }; kill 1",
                "echo ${v:-a #b} && kill 1",
                "[[ a =~ ^( #|b) ]]; kill 1",
                "x=${line%% #*}; kill 1",
                "x=${line%% #*} && kill 1",
                "echo 'a #b' | while read l; do l=${l%% #*}; kill 1; done",
                "echo ${x:-${y%% #*}}; kill 1",
                "echo ${v%% #*\nkill 1",
                "# don't\necho ${v/ #/x}; kill 1\n# it's",
                "echo ${v ; # don't\nkill 1\n# it's",
                "echo $(( 1 + #v )); kill 1",
                "[[ $a =~ #x ]]; kill 1",
                "[[ $a =~ #x ]]\nkill 1",
                "(ls)# don't\nkill 1 # it's",
                "(ls) # don't\nkill 1",
                "ls >/dev/null 2>&1 # don't\nkill 1",
                "echo $((1+1)) # don't\nkill 1",
                "{ ls; }# don't\nkill 1 # it's",
                "echo [[ # don't\nkill 1 # it's",
                "[[ a = a ]] # don't\nkill 1 # it's",
                "[[ a = a && # don't\n b = b ]]; kill 1 # it's",
                "if [[ a = a ]]; then # don't\nkill 1; fi # it's",
                "[[ -n x # don't\nkill 1 # it's",
                // Every reading is judged, so a comment that names a command is refused as
                // before.
                "ls # a; kill 1",
                // A comment right after the backtick that opens.
                "echo `# don't`\nkill 1 # it's",
            ] {
                assert!(raw_kill(line).is_some(), "{line:?}");
            }
            for line in [
                "ls # kill 1",
                "# kill 1",
                "git commit -m \"don't kill 1\"",
                "git commit -m 'a # b\nkill 1'",
                "cat <<'EOF'\n# don't\nkill 1\nEOF",
                "python3 - <<'E'\n# it's\nkill 1\nE",
            ] {
                assert_eq!(raw_kill(line), None, "{line:?}");
            }
        });
    }

    /// 100 kB of the shapes that cost the reader most. The limit is far above what it takes.
    #[test]
    fn a_long_line_is_read_in_time() {
        within(60, || {
            for unit in [
                "echo a; ",
                "cat <<EOF\n",
                "echo $((1<<2))\n",
                "x ",
                "# don't\n",
                "a 'b \"c ",
            ] {
                let line = unit.repeat(100_000 / unit.len());
                let at = std::time::Instant::now();
                raw_kill(&line);
                println!("{unit:?} x 100 kB: {:?}", at.elapsed());
            }
        });
    }

    #[test]
    fn herdr_writes_into_a_pane_are_found_where_they_hide() {
        let w = |line: &str| {
            herdr_writes(line)
                .into_iter()
                .map(|w| (w.session, w.target))
                .collect::<Vec<_>>()
        };
        let at = |s: Option<&str>, t: &str| vec![(s.map(str::to_string), t.to_string())];
        // a write into another session's pane, as the coordinator typed it
        assert_eq!(
            w("herdr --session s1 pane send-text wY9:p1 hi"),
            at(Some("s1"), "wY9:p1")
        );
        // `--session` and the remote options are accepted after the verb as well
        assert_eq!(
            w("herdr pane send-text --session s1 wY9:p1 hi"),
            at(Some("s1"), "wY9:p1")
        );
        assert_eq!(
            w("herdr agent prompt reviewer go --session=s1"),
            at(Some("s1"), "reviewer")
        );
        assert_eq!(w("herdr pane send-text p1 x --machine box"), vec![]);
        assert_eq!(w("herdr pane send-text p1 x --remote box"), vec![]);
        assert_eq!(
            w("herdr agent send-keys reviewer enter --session s1"),
            vec![]
        );
        for (line, target) in [
            ("herdr pane send-keys w1:p2 q", "w1:p2"),
            ("herdr pane run w1:p2 'just test'", "w1:p2"),
            (
                "herdr agent prompt reviewer 'go' --wait --timeout 9",
                "reviewer",
            ),
            (
                "herdr agent prompt --wait --timeout 9 reviewer go",
                "reviewer",
            ),
            ("herdr agent prompt --until idle reviewer go", "reviewer"),
            ("herdr agent send-keys reviewer y", "reviewer"),
            (
                "herdr agent send-keys reviewer y 2>&1 | tail -1",
                "reviewer",
            ),
            ("herdr pane send-keys w1:p2 enter h i enter", "w1:p2"),
            ("herdr agent send-keys reviewer ctrl+c", "reviewer"),
            ("/opt/homebrew/bin/herdr pane send-text p1 x", "p1"),
            ("sleep 1 && sh -c 'herdr pane send-text p1 x'", "p1"),
            ("HERDR_X=1 herdr pane send-text p1 x", "p1"),
        ] {
            assert_eq!(w(line), at(None, target), "{line}");
        }
        assert_eq!(
            w("herdr --session=other pane send-text p1 x"),
            at(Some("other"), "p1")
        );
        // every write in the line, so a harmless first one hides nothing
        assert_eq!(
            w("herdr pane run w1:p3 'npm test' && herdr agent prompt reviewer go"),
            [at(None, "w1:p3"), at(None, "reviewer")].concat()
        );
        for line in [
            "herdr pane read p1",
            "herdr agent get reviewer",
            "herdr agent start a --kind claude --pane p1",
            "herdr pane send-text --current hi",
            // repairing a terminal's input: named keys only, no text
            "herdr agent send-keys reviewer enter",
            "herdr agent send-keys reviewer enter 2>&1 | tail -1",
            "herdr --session eait agent send-keys reviewer enter > /dev/null 2>/dev/null",
            "herdr pane send-keys w1:p2 Esc",
            "herdr agent send-keys reviewer esc esc up enter",
            "herdr --machine box pane send-text p1 x",
            "herdr --remote box pane send-text p1 x",
            "ssh box herdr agent prompt reviewer go",
            "echo herdr pane send-text p1 x",
            "herdr pane send-text",
        ] {
            assert_eq!(w(line), vec![], "false alarm: {line}");
        }
    }

    #[test]
    fn another_sessions_socket_sits_where_herdr_puts_it() {
        let sock = |own: &str, me: &str, s: &str| {
            session_socket(std::path::Path::new(own), me, s)
                .map(|p| p.to_string_lossy().into_owned())
        };
        let named = "/h/sessions/s1/herdr.sock";
        assert_eq!(sock(named, "s1", "s1").as_deref(), Some(named));
        assert_eq!(
            sock(named, "s1", "s2").as_deref(),
            Some("/h/sessions/s2/herdr.sock")
        );
        assert_eq!(
            sock(named, "s1", "default").as_deref(),
            Some("/h/herdr.sock")
        );
        let default = "/h/herdr.sock";
        assert_eq!(
            sock(default, "default", "default").as_deref(),
            Some(default)
        );
        assert_eq!(
            sock(default, "default", "s1").as_deref(),
            Some("/h/sessions/s1/herdr.sock")
        );
    }

    #[test]
    fn a_refused_pane_write_is_recorded_without_its_text() {
        let w = herdr_writes("herdr pane send-text dv 'my password is s3cret'").remove(0);
        let record = pane_refused("h".into(), "w1:p1".into(), "agent:h/s/a".into(), &w);
        let written = serde_json::to_string(&crate::event::Known::PaneRefused(record)).unwrap();
        assert!(
            written.contains(r#""command":"herdr pane send-text""#),
            "{written}"
        );
        assert!(!written.contains("s3cret"), "{written}");
    }

    #[test]
    fn a_pane_another_agent_holds_is_refused_your_own_passes() {
        let w = |s: Option<&str>| HerdrWrite {
            session: s.map(str::to_string),
            target: "dv".into(),
            cmd: "herdr pane send-text dv hi".into(),
        };
        let held =
            |pane: &str| json!({ "agent": { "agent": "claude", "name": "dv", "pane_id": pane } });
        let me = Some(("s1", "wA:p1"));
        assert_eq!(
            pane_holder(me, &w(None), &held("wB:p1")),
            Some(("dv".to_string(), "wB:p1".to_string()))
        );
        assert_eq!(pane_holder(me, &w(None), &held("wA:p1")), None);
        assert_eq!(pane_holder(me, &w(Some("s1")), &held("wA:p1")), None);
        // the same pane id in another session is another pane
        assert!(pane_holder(me, &w(Some("other")), &held("wA:p1")).is_some());
        // a caller with no pane id of its own owns no pane
        assert!(pane_holder(None, &w(None), &held("wA:p1")).is_some());
        // a pane no agent holds (a dev server's shell) passes
        assert_eq!(pane_holder(me, &w(None), &json!({})), None);
        assert_eq!(pane_holder(me, &w(None), &json!({ "agent": null })), None);
        // a named pane back at its shell: herdr 0.9.5 omits the inner `agent` key (#402)
        let shell: serde_json::Value = serde_json::from_str(crate::host::tests::AT_SHELL).unwrap();
        assert_eq!(pane_holder(me, &w(None), &shell), None);

        let msg = pane_refusal(&w(None), "dv", "wB:p1");
        assert!(msg.contains("agent-fleet tell dv TYPE"), "{msg}");
        assert!(msg.contains("Blocked: herdr pane send-text dv hi"), "{msg}");
    }

    #[test]
    fn a_head_move_in_an_agent_panes_main_checkout_is_refused() {
        let root = tempfile::tempdir().unwrap();
        // A repository's own checkout has a .git directory; a linked worktree's is a file.
        let main = root.path().join("main");
        std::fs::create_dir_all(main.join(".git")).unwrap();
        let wt = root.path().join("wt");
        std::fs::create_dir(&wt).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: /somewhere/worktrees/wt").unwrap();
        let bare = root.path().join("elsewhere");
        std::fs::create_dir(&bare).unwrap();
        let call = |cmd: &str, cwd: &std::path::Path| {
            main_checkout_move(
                &json!({ "tool_name": "Bash", "tool_input": { "command": cmd }, "cwd": cwd })
                    .to_string(),
            )
        };
        // A real dir inside the main checkout: a `cd`/`-C` into it still runs the move there.
        std::fs::create_dir(main.join("src")).unwrap();
        for cmd in [
            "git checkout main",
            "git checkout -b x",
            "git checkout -bx",
            "git checkout -B x",
            "git checkout -Bx",
            "git checkout -d v1",
            "git checkout --detach v1",
            "git checkout --orphan n",
            "git checkout -",
            "git switch other",
            "git switch -",
            "git rebase main",
            "git rebase -i HEAD~3",
            "git reset --hard origin/main",
            "git reset --soft HEAD~2",
            "git reset --keep x",
            "git reset origin/main",
            "git reset HEAD~3",
            "git checkout missing",
            "gh pr checkout 7",
            "gh -R o/r pr checkout 7",
            "sudo git checkout main",
            "sh -c 'git switch x'",
            "cd src && git checkout x",
            "git -C src checkout x",
            "GIT_WORK_TREE=/r git checkout x",
            "git --work-tree=/r checkout x",
            "git --work-tree /r checkout x",
            "git checkout --conflict merge x",
        ] {
            assert!(
                call(cmd, &main).is_some(),
                "{cmd} passes in a main checkout"
            );
        }
        // A directory named like a ref is still a switch candidate: git prefers the branch.
        std::fs::create_dir(main.join("docs")).unwrap();
        assert!(call("git checkout docs", &main).is_some());
        // A `git -C` into a linked worktree works on it, not on the shared checkout.
        assert_eq!(
            call(&format!("git -C {} checkout x", wt.display()), &main),
            None
        );
        for cmd in ["git checkout main", "git switch x", "git rebase main"] {
            assert_eq!(call(cmd, &wt), None, "a linked worktree: {cmd}");
            assert_eq!(call(cmd, &bare), None, "no checkout: {cmd}");
        }
        for cmd in [
            "git checkout -- file",
            "git checkout -q -- file",
            "git checkout main -- file",
            "git checkout --conflict merge -- file",
            "git checkout --pathspec-from-file f",
            "git checkout",
            "git checkout .",
            "git status",
            "git log",
            "git reset",
            "git reset HEAD",
            "git reset @",
            "git reset --soft",
            "git reset --soft HEAD",
            "git reset --hard",
            "git reset --hard HEAD",
            "git reset -- file",
            "git reset HEAD~2 -- f",
            "git rebase --abort",
            "git rebase --continue",
            "git rebase --skip",
            "git rebase --quit",
            "git rebase --edit-todo",
            "git rebase --show-current-patch",
            "git --git-dir=/r/.git checkout x",
            "git -C ~/r checkout x",
            "git -C $R checkout x",
            "GIT_DIR=/r/.git git checkout x",
            "env GIT_DIR=/r/.git git checkout x",
            "cd $R && git checkout x",
            "cd - && git checkout x",
            "cd && git checkout x",
            "cd ~/r && git checkout x",
            "cd nosuchdir && git checkout x",
            "popd && git checkout x",
            "ssh host git checkout x",
            "gh pr view 7",
            "gh pr diff 7",
        ] {
            for cwd in [&main, &wt, &bare] {
                assert_eq!(call(cmd, cwd), None, "{cmd}");
            }
        }
        // Not a Bash tool call, or a payload with no cwd: the hook's own dir decides.
        assert_eq!(
            main_checkout_move(
                &json!({ "tool_name": "Read", "tool_input": { "command": "git checkout x" }, "cwd": &main })
                    .to_string()
            ),
            None
        );
        assert_eq!(
            main_checkout_move(
                &json!({ "tool_name": "Bash", "tool_input": { "command": "git status" } })
                    .to_string()
            ),
            None
        );
        // A bare word that names an existing file is a pathspec, not a ref.
        std::fs::write(main.join("f.rs"), "x").unwrap();
        assert_eq!(call("git checkout f.rs", &main), None);
        assert_eq!(call("git reset f.rs", &main), None);
        // A `cd`/`pushd` to a literal dir retargets the git command: into a worktree it
        // passes, into the repository's own checkout it is refused, and a dir that does
        // not exist yet (`git worktree add` would create it) passes.
        assert_eq!(call("cd ../wt && git switch -c feat", &main), None);
        assert_eq!(
            call(
                "git worktree add ../newtree && cd ../newtree && git switch -c feat",
                &main
            ),
            None
        );
        let m = main.to_str().unwrap();
        for cmd in [
            format!("cd {m} && git checkout x"),
            format!("pushd {m} && git checkout x"),
            format!("git -C {m} checkout x"),
        ] {
            assert!(call(&cmd, &wt).is_some(), "{cmd}");
        }
    }

    /// Whether the call is refused in a main checkout, and in a linked worktree. `{MAIN}` and
    /// `{WT}` in the line are their folders.
    fn refused_in(line: &str) -> (bool, bool) {
        let root = tempfile::tempdir().unwrap();
        let (main, wt) = (root.path().join("main"), root.path().join("wt"));
        std::fs::create_dir_all(main.join(".git")).unwrap();
        std::fs::create_dir(&wt).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: /somewhere/worktrees/wt").unwrap();
        let line = line
            .replace("{MAIN}", main.to_str().unwrap())
            .replace("{WT}", wt.to_str().unwrap());
        let refused = |cwd: &Path| {
            let call =
                json!({ "tool_name": "Bash", "tool_input": { "command": line }, "cwd": cwd });
            main_checkout_move(&call.to_string()).is_some()
        };
        (refused(&main), refused(&wt))
    }

    /// #2959: a reading that sees no comment has the switch once more, after all of the first one.
    #[test]
    fn a_later_cd_does_not_move_a_switch_with_a_comment() {
        for line in [
            "cd {WT}; git switch b # note\ncd {MAIN}",
            "cd {WT}; git switch b # note\ncd {MAIN} # back",
            "cd {WT} && git switch b # it's\ncd {MAIN}\n# it's",
            "sh -c 'cd {WT}; git switch b # note\ncd {MAIN}'",
            "cd {WT}; env -S 'git switch b' # note\ncd {MAIN}",
        ] {
            assert_eq!(refused_in(line), (false, false), "{line:?}");
        }
        // From the worktree itself; in the main checkout the switch is refused as ever.
        let line = "git switch b # note\ncd {MAIN}";
        assert_eq!(refused_in(line), (true, false));
    }

    #[test]
    fn a_switch_some_mix_of_readings_puts_in_the_main_checkout_is_refused() {
        for line in [
            "cd {MAIN}; git switch b # note",
            "cd {MAIN} # note\ngit switch b # note",
            "cd {WT} # note\ncd {MAIN}\ngit switch b # note\ncd {WT}",
            "sh -c 'cd {MAIN} # it is\ngit switch b # note'",
            // No one reading has both the `cd` and the switch.
            "x=${y%% #*}; cd {MAIN}\n{ ls; }# don't\ngit switch b # it's",
            "# don't\ncd {MAIN}\nls # it's\nx=\"$(echo \"a # b\")\"; git switch b",
            // Text that runs again, or later than it stands.
            "while read x; do\ngit switch b # note\ncd {MAIN}\ndone",
            "for x in 1 2; do git switch b # note\ncd {MAIN}; done",
            "f() {\ngit switch b # note\n}\ncd {MAIN}\nf",
            "f ( ) {\ngit switch b # note\n}\ncd {MAIN}\nf",
            "function f {\ngit switch b # note\n}\ncd {MAIN}\nf",
            "trap 'git switch b # note' EXIT\ncd {MAIN}\neval 'git switch b # x'",
            "x='git switch b'; git switch b # note\ncd {MAIN}; ev\\al \"$x\"",
            // The same words twice, and each reading sees another one of them.
            "git switch b # don't\ncd {MAIN}\nls # it's\nx=\"$(echo \"a # b\")\"; git switch b # don't",
        ] {
            assert!(refused_in(line).1, "{line:?}");
        }
        // No reading has the last switch: it stands in what they take for a quote.
        let line = "git switch b # note\ncd {MAIN}\nx=\"$(cat <<'E'\nsay \"a # b\" don't\nE\n)\" # don't\n\
                    git switch b # say \"x";
        assert!(refused_in(line).1);
        // A `cd` before the switch that may not have moved its shell.
        for line in [
            "sh -c 'cd {WT}'; git switch b # note\ncd {MAIN}",
            "(cd {WT}); git switch b # note\ncd {MAIN}",
            "cd {WT} | cat; git switch b # note\ncd {MAIN}",
            "cd {WT} & git switch b # note\ncd {MAIN}",
            "false && cd {WT}; git switch b # note\ncd {MAIN}",
            "true || cd {WT}; git switch b # note\ncd {MAIN}",
            "if false; then cd {WT}; fi; git switch b # note\ncd {MAIN}",
        ] {
            assert!(refused_in(line).0, "{line:?}");
        }
        // The first of these readings has it right, and passes; the last one misses the `cd`.
        let line = "# don't\ncd {WT}\n# it's\ngit switch b";
        assert_eq!(refused_in(line), (false, false));
    }

    #[test]
    fn what_env_splits_is_judged_as_a_line() {
        for line in [
            "env -S 'kill 1'",
            "env -S 'kill' 1",
            "env -S kill 1",
            "env '-Skill 1'",
            "env -iS 'kill 1'",
            "env -i -u A B=1 -S 'C=2 kill 1'",
            "env -uS -S 'kill 1'",
            "env -C /x -S 'kill 1'",
            "env --split-string 'kill 1'",
            "env '--split-string=kill 1'",
            "env '--split=kill 1'",
            "/usr/bin/env -S 'sudo kill 1'",
            "X=1 sudo -u a env -S 'kill 1'",
            "sh -c \"env -S 'kill 1'\"",
            "env -S \"sh -c 'kill 1'\"",
            "env -S 'sh -c' 'ls; kill 1'",
            "env -S 'env -S \"kill 1\"'",
            "env -S 'kill\\_1'",
            "find . -exec env -S 'kill 1' \\;",
            // As before: what follows the value.
            "env -S 'X=1' kill 1",
        ] {
            assert!(raw_kill(line).is_some(), "{line:?}");
        }
        for line in [
            "env -S 'ls -l' /x",
            "env -S 'git commit' -m 'a; kill 1'",
            "env -S 'echo' \"it's; kill 1\"",
            "env -u S 'kill 1'",
            "env ls -S 'kill 1'",
            "env -S",
            "env -S 'kill -0 1'",
        ] {
            assert_eq!(raw_kill(line), None, "{line:?}");
        }
        assert!(agent_start("env -S 'claude'", true).is_some());
        assert!(agent_start("env -S 'claude -p' hi", true).is_none());
        assert_eq!(
            herdr_writes("env -S 'herdr pane run' w1:p2 ls"),
            herdr_writes("herdr pane run w1:p2 ls")
        );
        assert_eq!(refused_in("env -S 'git switch b'"), (true, false));
        assert_eq!(
            refused_in("GIT_DIR=/r/.git env -S 'git switch b'"),
            (false, false)
        );
        // A `cd` in there is another process's.
        assert_eq!(refused_in("env -S 'cd {WT}'; git switch b"), (true, false));
        assert_eq!(
            refused_in("env -S 'cd {MAIN}'; git switch b"),
            (true, false)
        );
        assert_eq!(
            refused_in("env -S 'sh -c \"cd {WT}; git switch b\"'"),
            (false, false)
        );
        within(20, || {
            raw_kill(&"env -S a ".repeat(10_000));
            raw_kill(&"env -S 'X=1' ".repeat(10_000));
        });
    }

    /// A fake `agent.get` endpoint: answers held=true with a running agent, held=false with
    /// a pane back at its shell.
    fn fake_agent_get(
        dir: &std::path::Path,
        held: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> String {
        let sock = dir.join("h.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        tokio::spawn(async move {
            while let Ok((s, _)) = listener.accept().await {
                let held = held.clone();
                tokio::spawn(async move {
                    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
                    let (rd, mut wr) = s.into_split();
                    let _ = tokio::io::BufReader::new(rd).lines().next_line().await;
                    let inner = if held.load(std::sync::atomic::Ordering::SeqCst) {
                        json!({ "agent": "claude", "name": "a", "pane_id": "w:1" })
                    } else {
                        json!({ "name": "p", "pane_id": "w:1" })
                    };
                    let reply = json!({ "id": "fleet", "result": { "agent": inner } });
                    let _ = wr.write_all(format!("{reply}\n").as_bytes()).await;
                });
            }
        });
        sock.to_str().unwrap().to_string()
    }

    #[tokio::test]
    async fn a_persons_pane_or_shell_is_never_an_agent_pane() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let held = std::sync::Arc::new(AtomicBool::new(true));
        let sock = fake_agent_get(dir.path(), held.clone());
        // The pane's own env: herdr answers whether an agent holds the pane.
        let pane = |k: &str| match k {
            "HERDR_SOCKET_PATH" => Some(sock.clone()),
            "HERDR_PANE_ID" => Some("w:1".into()),
            _ => None,
        };
        assert!(agent_pane_env(&pane).await, "a pane an agent holds");
        held.store(false, Ordering::SeqCst);
        assert!(
            !agent_pane_env(&pane).await,
            "a pane back at its shell is a person's"
        );
        // A socket that never answers: the pane is a person's.
        assert!(
            !agent_pane_env(&|k| match k {
                "HERDR_SOCKET_PATH" =>
                    Some(dir.path().join("gone.sock").to_string_lossy().into_owned()),
                "HERDR_PANE_ID" => Some("w:1".into()),
                _ => None,
            })
            .await
        );
        // With no socket the marks spawn gave an Orca pane decide — both, not either.
        assert!(
            agent_pane_env(&|k| match k {
                "AGENT_FLEET_AGENT" | "AGENT_FLEET_INSTANCE" => Some("x".into()),
                _ => None,
            })
            .await
        );
        for mark in [
            "AGENT_FLEET_AGENT",
            "AGENT_FLEET_INSTANCE",
            "HERDR_PANE_ID",
            "HERDR_ENV",
        ] {
            assert!(
                !agent_pane_env(&|k| (k == mark).then(|| "x".to_string())).await,
                "{mark} alone"
            );
        }
        assert!(!agent_pane_env(&|_| None).await, "a plain shell");
        // The whole guard: a move is refused in the pane an agent holds, and passes in one
        // back at its shell.
        held.store(true, Ordering::SeqCst);
        let main = dir.path().join("main");
        std::fs::create_dir_all(main.join(".git")).unwrap();
        let call = |cmd: &str| {
            json!({ "tool_name": "Bash", "tool_input": { "command": cmd }, "cwd": &main })
                .to_string()
        };
        assert!(
            checkout_guard_env(&call("git checkout x"), &pane)
                .await
                .is_some()
        );
        held.store(false, Ordering::SeqCst);
        assert_eq!(
            checkout_guard_env(&call("git checkout x"), &pane).await,
            None
        );
    }

    #[tokio::test]
    async fn a_line_without_a_move_never_asks_the_socket() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("main");
        std::fs::create_dir_all(main.join(".git")).unwrap();
        // A socket that counts its hits and never replies.
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let sock = dir.path().join("h.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let h = hits.clone();
        tokio::spawn(async move {
            while listener.accept().await.is_ok() {
                h.fetch_add(1, Ordering::SeqCst);
            }
        });
        let pane = |k: &str| match k {
            "HERDR_SOCKET_PATH" => Some(sock.to_string_lossy().into_owned()),
            "HERDR_PANE_ID" => Some("w:1".into()),
            _ => None,
        };
        let call = |cmd: &str| {
            json!({ "tool_name": "Bash", "tool_input": { "command": cmd }, "cwd": &main })
                .to_string()
        };
        // The pure part decides first: a line with no move asks herdr nothing.
        for cmd in ["ls", "git status", "cd /x && ls", "git checkout -- f"] {
            assert_eq!(checkout_guard_env(&call(cmd), &pane).await, None, "{cmd}");
        }
        assert_eq!(hits.load(Ordering::SeqCst), 0, "no move asks no socket");
        // A move on a socket that accepts but never replies waits its second and passes.
        assert_eq!(
            checkout_guard_env(&call("git checkout x"), &pane).await,
            None
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    /// The `PreToolUse` example of Grok Build 2.0.25's own hook documentation.
    #[test]
    fn groks_call_is_read_and_one_that_cannot_be_is_refused() {
        let call = json!({
            "hookEventName": "pre_tool_use", "hook_event_name": "PreToolUse",
            "sessionId": "abc-123", "cwd": "/w", "workspaceRoot": "/w",
            "permissionMode": "default", "toolName": "run_terminal_command",
            "toolInput": { "command": "kill 4242" }, "toolUseId": "t1",
            "toolInputTruncated": false,
        });
        let read = |call: &str| from_grok(call, None);
        let known = read(&call.to_string()).unwrap();
        assert!(hook(&known).unwrap().contains("kill 4242"));
        // The same call unread would have passed: that is why `--grok` exists.
        assert_eq!(hook(&call.to_string()), None);
        let mut older = call.clone();
        older["toolName"] = json!("run_terminal_cmd");
        older["toolInput"]["command"] = json!("git status");
        assert_eq!(hook(&read(&older.to_string()).unwrap()), None);
        for (from, to) in [("toolName", "tool_name"), ("toolInput", "tool_input")] {
            let renamed = call
                .to_string()
                .replace(&format!("\"{from}\""), &format!("\"{to}\""));
            assert!(read(&renamed).is_err(), "{from}");
        }
        let renamed = call.to_string().replace("\"command\"", "\"cmd\"");
        assert!(read(&renamed).is_err());
        for (field, value) in [
            ("toolName", json!("use_tool")),
            ("toolName", json!("Bash")),
            ("toolInput", json!({})),
            ("toolInputTruncated", json!(true)),
        ] {
            let mut bad = call.clone();
            bad[field] = value;
            assert!(read(&bad.to_string()).is_err(), "{bad}");
        }
        assert!(read("not json").is_err());
        for line in [
            "mv .grok .grok-moved",
            "echo '{}' > .GROK/hooks/new.json",
            "cd .claude && echo x > settings.json",
        ] {
            let mut aimed = call.clone();
            aimed["toolInput"]["command"] = json!(line);
            assert_eq!(read(&aimed.to_string()), Err(GROK_PROTECTED), "{line}");
        }
    }

    /// The file tools' names and inputs as Grok Build 2.0.25 printed its own calls; no hook
    /// payload of one was captured, so the envelope is the shell tool's.
    #[test]
    fn groks_file_tools_cannot_change_what_guards_the_agent() {
        let d = tempfile::tempdir().unwrap();
        let (tree, home) = (d.path().join("repo"), d.path().join("home"));
        for dir in [
            tree.join(".grok/hooks"),
            tree.join("src"),
            home.join(".claude"),
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::os::unix::fs::symlink(tree.join(".grok"), tree.join("innocent")).unwrap();
        std::os::unix::fs::symlink(d.path().join("nowhere"), tree.join("dangling")).unwrap();
        let grok_home = d.path().join("elsewhere");
        std::fs::create_dir_all(&grok_home).unwrap();
        let call = |tool: &str, input: serde_json::Value| {
            let call = json!({"toolName": tool, "cwd": &tree, "toolInput": input,
                              "toolInputTruncated": false});
            from_grok(&call.to_string(), Some(&grok_home))
        };
        let at = |p: &Path| p.display().to_string();

        let hook_file = at(&tree.join(".grok/hooks/agent-fleet.json"));
        assert_eq!(
            call("Delete", json!({ "path": hook_file })),
            Err(GROK_PROTECTED)
        );
        let written = json!({ "file_path": hook_file, "content": "{\"hooks\":{}}" });
        assert_eq!(call("write", written), Err(GROK_PROTECTED));
        for target in [
            at(&home.join(".claude/settings.json")),
            at(&home.join(".claude")),
            ".claude/settings.local.json".into(),
            ".GROK/hooks/new.json".into(),
            "innocent/hooks/agent-fleet.json".into(),
            "src/../.grok/config.toml".into(),
            "dangling".into(),
            "no-such/../x".into(),
            "src".into(),
            ".".into(),
            at(&grok_home.join("trusted_folders.toml")),
        ] {
            for tool in GROK_WRITES {
                assert_eq!(
                    call(tool, json!({ "file_path": target })),
                    Err(GROK_PROTECTED),
                    "{tool} {target}"
                );
            }
        }
        let second = json!({ "file_path": "src/a.rs", "new_path": ".grok/x" });
        assert_eq!(call("search_replace", second), Err(GROK_PROTECTED));

        for target in ["src/a.rs", "note.txt", ".claude/skills/a.md"] {
            let passed = call("write", json!({ "file_path": target })).unwrap();
            assert_eq!(hook(&passed), None, "{target}");
        }
        for tool in GROK_HARMLESS {
            assert!(call(tool, json!({ "path": hook_file })).is_ok(), "{tool}");
        }
        for (tool, input) in [
            ("write", json!({ "content": "x" })),
            ("write", json!({ "file_path": 1 })),
            ("write", json!("x")),
            ("use_tool", json!({})),
            ("image_gen", json!({})),
        ] {
            assert_eq!(call(tool, input), Err(GROK_UNKNOWN_CALL), "{tool}");
        }
    }

    /// Grok Build 2.0.25's web calls, by the names and inputs its guard was asked with.
    fn grok_asks(tool: &str, input: serde_json::Value) -> Result<String, &'static str> {
        let call = json!({"toolName": tool, "cwd": "/w", "toolInput": input,
                          "toolInputTruncated": false});
        from_grok(&call.to_string(), None)
    }

    #[test]
    fn groks_web_search_passes() {
        let passed = grok_asks("web_search", json!({ "query": "rust release" })).unwrap();
        assert_eq!(hook(&passed), None);
    }

    #[test]
    fn groks_page_tool_is_refused() {
        let page = json!({ "url": "https://example.com/" });
        assert_eq!(grok_asks("web_fetch", page), Err(GROK_UNKNOWN_CALL));
    }

    #[test]
    fn a_tool_of_groks_nobody_knows_is_refused() {
        for input in [json!({ "query": "x" }), json!({})] {
            assert_eq!(grok_asks("made_up_tool", input), Err(GROK_UNKNOWN_CALL));
        }
    }

    #[test]
    fn a_name_that_only_looks_like_groks_web_search_is_refused() {
        for name in [
            "web_search_2",
            "my_web_search",
            "mcp__x__web_search",
            "Web_Search",
            "WebSearch",
            "web-search",
            " web_search",
            "web_search\n",
            "web_search/web_fetch",
            "",
        ] {
            let query = json!({ "query": "x" });
            assert_eq!(grok_asks(name, query), Err(GROK_UNKNOWN_CALL), "{name:?}");
        }
    }

    #[test]
    fn agys_call_is_read_and_one_that_cannot_be_is_refused() {
        let call = |tool: &str, args: serde_json::Value| {
            from_agy(&json!({"toolCall": {"name": tool, "args": args}, "cwd": "/w"}).to_string())
        };
        for (tool, args) in [
            ("run_command", json!({"CommandLine": "kill 1"})),
            ("send_command_input", json!({"Input": "kill 1\n"})),
        ] {
            let read = call(tool, args).unwrap().unwrap();
            assert!(hook(&read).is_some(), "{tool}: {read}");
        }
        // The folder the guards judge by stands beside `toolCall`, not in its arguments.
        let read = call("run_command", json!({"CommandLine": "ls", "Cwd": "/else"}));
        let read: serde_json::Value = serde_json::from_str(&read.unwrap().unwrap()).unwrap();
        assert_eq!(read["cwd"], "/w");
        // Keys that are a bare Enter.
        assert!(
            call("send_command_input", json!({"Input": "\n"}))
                .unwrap()
                .is_some()
        );
        for tool in ["view_file", "command_status"] {
            assert_eq!(call(tool, json!({})), Ok(None), "{tool}");
        }
        for (tool, args) in [
            ("run_command", json!({})),
            ("run_command", json!({"CommandLine": " "})),
            ("run_command", json!({"CommandLine": 1})),
            ("send_command_input", json!({})),
            ("exec_shell", json!({"CommandLine": "ls"})),
        ] {
            assert_eq!(
                call(tool, args.clone()),
                Err(AGY_UNKNOWN_CALL),
                "{tool} {args}"
            );
        }
        for broken in ["", "{", "{}", r#"{"toolCall":{}}"#] {
            assert_eq!(from_agy(broken), Err(AGY_UNKNOWN_CALL), "{broken}");
        }
    }
}
