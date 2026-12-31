//! What `hook bash` also refuses for a claude the fleet marked, once it asks nothing
//! (`bypassPermissions`), before the fleet widens one that far (#2894, P4b): deleting outside its
//! own folders, pushing by force or to a default branch, `reset`/`clean` in another repository,
//! writing the forge with `gh`, and taking away what worktrees share. It guards against a slip,
//! not an agent that wants round it.

use std::path::{Path, PathBuf};

use crate::program::start::{SCRATCH, TREE, WIDE as MARK};

use super::hook::{
    Hash, SHELLS, WRAPPERS, base, comment_starts, has_own, launched, reading, resolved, ssh_line,
    stripped,
};

/// Runs git in a folder. The caller passes it in: `git` uses this module, not the other way.
pub(crate) type Git = dyn Fn(&Path, &[&str]) -> std::process::Command;

/// The refusal of this call, or `None`: it passes, or the level does not hold for this caller.
/// Everything it cannot read is refused. `agy`: Antigravity's call, whose hook line names its tree.
pub(crate) fn refusal(
    stdin: &str,
    env: &dyn Fn(&str) -> Option<String>,
    git: &Git,
    agy: bool,
) -> Option<String> {
    if !marked(env) {
        return None;
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(stdin) else {
        return Some(UNKNOWN_CALL.into());
    };
    let Some(tool) = v["tool_name"].as_str() else {
        return Some(UNKNOWN_CALL.into());
    };
    // A payload that names no mode is judged: a changed one must not switch this off.
    if v["permission_mode"]
        .as_str()
        .is_some_and(|m| m != "bypassPermissions")
    {
        return None;
    }
    if !matches!(tool, "Bash" | "exec" | "Monitor") {
        return None;
    }
    let input = &v["tool_input"];
    let Some(line) = input["command"].as_str() else {
        // A Monitor of a socket runs nothing.
        return (tool != "Monitor" || !input["ws"].is_object()).then(|| UNKNOWN_CALL.into());
    };
    // Today's guards match `Bash|exec` alone.
    if tool == "Monitor" {
        let as_bash = serde_json::json!({ "tool_name": "Bash", "tool_input": { "command": line } });
        if let Some(why) = super::hook::hook(&as_bash.to_string()) {
            return Some(why);
        }
    }
    let cwd = v["cwd"].as_str().and_then(|c| resolved(Path::new(c)));
    // Where a comment starts is the shell's to say, so a line with a `#` is judged in each
    // reading, by itself: the folder and the branch of one say nothing of another.
    let hows = [Hash::Known, Hash::Comment, Hash::Word];
    let hows = &hows[..if line.contains('#') { 3 } else { 1 }];
    hows.iter()
        .find_map(|&how| Judge::new(env, git, how, agy).line_refusal(line, cwd.clone()))
}

/// Whether the fleet's start marked the agent this hook runs for.
pub(crate) fn marked(env: &dyn Fn(&str) -> Option<String>) -> bool {
    env(MARK).is_some_and(|v| !v.is_empty())
}

const UNKNOWN_CALL: &str = "agent-fleet: the fleet's guard cannot read this tool call, so it is \
refused for an agent that asks nothing.";

/// A part of a word only the shell can say: a substitution, a brace or an unknown expansion.
const UNREAD: char = '\u{1}';
/// Around the name of a variable.
const VAR: char = '\u{2}';
/// `{}`, where `find` puts what it found.
const FOUND: char = '\u{3}';
/// A substitution: unread too, and its line is judged where it stands.
const SUB: char = '\u{6}';
/// A subshell opens and closes: what `cd` did inside does not last.
const OPEN: &str = "\u{4}";
const CLOSE: &str = "\u{5}";

/// The names the guard expands itself.
const KNOWN: [&str; 4] = ["TMPDIR", "CLAUDE_PROJECT_DIR", "HOME", "PWD"];
const DELETERS: [&str; 4] = ["rm", "rmdir", "unlink", "shred"];
/// More matches of one glob than this are not looked through.
const MATCHES: usize = 10_000;
/// How far the reader looks ahead of a brace: a line of many costs no more than this for each,
/// since a hook out of time passes.
const LOOK: usize = 512;

/// A line with what only the shell can say marked, and the lines its substitutions run.
struct Read {
    line: String,
    inner: Vec<String>,
    how: Hash,
}

fn is_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !s.starts_with(|c: char| c.is_ascii_digit())
}

/// Where the here-document whose `<<` ends at `i` names its end.
fn delimiter(c: &[char], mut i: usize) -> Option<String> {
    if c.get(i) == Some(&'-') {
        i += 1;
    }
    while c.get(i) == Some(&' ') {
        i += 1;
    }
    let word: String = c[i.min(c.len())..]
        .iter()
        .take_while(|c| !matches!(c, ' ' | '\t' | '\n' | ';' | '&' | '|' | ')' | '<' | '>'))
        .filter(|c| !matches!(c, '\'' | '"' | '\\'))
        .collect();
    (!word.is_empty()).then_some(word)
}

/// Copies the bodies of the here-documents `ends` names, from `i`; returns where they stop.
fn bodies(c: &[char], mut i: usize, ends: &mut Vec<String>, out: &mut String) -> usize {
    for end in ends.drain(..) {
        while i < c.len() {
            let n = c[i..]
                .iter()
                .position(|&x| x == '\n')
                .map_or(c.len(), |n| i + n);
            let body: String = c[i..n].iter().collect();
            out.push_str(&body);
            out.push('\n');
            i = n + 1;
            if body.trim_start_matches('\t') == end {
                break;
            }
        }
    }
    i.min(c.len())
}

/// Reads `c` from `i` up to `until` (a `)` or a backtick, `None` for the whole), and returns
/// where that stands.
fn read(c: &[char], mut i: usize, until: Option<char>, r: &mut Read) -> usize {
    let (mut quoted, mut depth, mut ends) = (false, 0u32, Vec::new());
    let mut prev = None;
    // Parentheses deep in `((…))`, and whether a `[[` is open: neither holds a comment.
    let (mut arith, mut testing) = (0u32, false);
    // How deep in parentheses each open `case` stands: the `)` of its patterns closes none.
    let mut cases = Vec::new();
    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
        let before = prev.replace(ch);
        match ch {
            '\\' => {
                r.line.push(ch);
                r.line.extend(next);
                i += 2;
                continue;
            }
            '`' if until == Some('`') => return i,
            '`' => {
                i = substitution(c, i + 1, '`', r);
                continue;
            }
            '$' => {
                i = dollar(c, i, r);
                continue;
            }
            '"' => quoted = !quoted,
            _ if quoted => {}
            '\'' => {
                // One that is never closed quotes nothing, as in `reading`.
                if let Some(n) = c[i + 1..].iter().position(|&x| x == '\'') {
                    r.line.extend(&c[i..i + n + 2]);
                    i += n + 2;
                    continue;
                }
            }
            '#' if comment_starts(before) || (r.how == Hash::Comment && before == Some('}')) => {
                match r.how {
                    // No comment, or one whose words are no arguments of what stands before it:
                    // they are judged as commands of their own.
                    Hash::Word => {
                        r.line.push(';');
                        i += 1;
                        continue;
                    }
                    Hash::Known if arith > 0 || testing => {}
                    _ => {
                        while i < c.len()
                            && c[i] != '\n'
                            && until.is_none_or(|u| u != '`' || c[i] != u)
                        {
                            i += 1;
                        }
                        continue;
                    }
                }
            }
            '[' if next == Some('[')
                && comment_starts(before)
                && c.get(i + 2).is_some_and(|c| c.is_whitespace()) =>
            {
                testing = true;
            }
            ']' if next == Some(']') => testing = false,
            // A shift, no here-document.
            '<' if next == Some('<') && arith > 0 => {
                r.line.push(' ');
                i += 2;
                continue;
            }
            '<' if next == Some('<') && c.get(i + 2) != Some(&'<') => {
                ends.extend(delimiter(c, i + 2));
                r.line.push_str("<<");
                i += 2;
                continue;
            }
            '<' | '>' if next == Some('(') => {
                i = substitution(c, i + 2, ')', r);
                continue;
            }
            ')' if cases.last() == Some(&depth) => {
                r.line.push(';');
                i += 1;
                continue;
            }
            ')' if until == Some(')') && depth == 0 => return i,
            '(' | ')' => {
                depth = if ch == '(' {
                    depth + 1
                } else {
                    depth.saturating_sub(1)
                };
                // The one before it is `$((`'s first.
                let second = i > 0 && c[i - 1] == '(';
                if ch == ')' {
                    arith = arith.saturating_sub(1);
                } else if arith > 0 || next == Some('(') || second {
                    arith += 1;
                }
                let mark = if ch == '(' { OPEN } else { CLOSE };
                r.line.push_str(&format!(";{mark};"));
                i += 1;
                continue;
            }
            '{' if next == Some('}') => {
                r.line.push(FOUND);
                i += 2;
                continue;
            }
            'c' if comment_starts(before) && opens_case(&c[i..]) => cases.push(depth),
            'e' if comment_starts(before)
                && c[i..].starts_with(&['e', 's', 'a', 'c'])
                && c.get(i + 4).is_none_or(|c| !c.is_alphanumeric()) =>
            {
                cases.pop();
            }
            '{' => {
                let ahead = c[i + 1..].iter().take(LOOK);
                let word: String = ahead.take_while(|c| !c.is_whitespace()).collect();
                let list = word.find('}').map(|n| &word[..n]);
                if let Some(list) = list.filter(|l| l.contains(',') || l.contains("..")) {
                    r.line.push(UNREAD);
                    i += list.chars().count() + 2;
                    continue;
                }
            }
            '\n' if !ends.is_empty() => {
                r.line.push(ch);
                i = bodies(c, i + 1, &mut ends, &mut r.line);
                testing = false;
                continue;
            }
            '\n' => testing = false,
            _ => {}
        }
        r.line.push(ch);
        i += 1;
    }
    c.len()
}

/// A substitution that opened before `i`: its line is judged by itself.
fn substitution(c: &[char], i: usize, until: char, r: &mut Read) -> usize {
    let mut inner = Read {
        line: String::new(),
        inner: Vec::new(),
        how: r.how,
    };
    let end = read(c, i, Some(until), &mut inner);
    r.inner.push(c[i.min(end)..end].iter().collect());
    r.line.push(SUB);
    end + 1
}

/// What the `$` at `i` begins; returns where the line goes on.
fn dollar(c: &[char], i: usize, r: &mut Read) -> usize {
    let mut var = |name: &str| {
        r.line.push(VAR);
        r.line.push_str(name);
        r.line.push(VAR);
    };
    match c.get(i + 1) {
        Some('(') => substitution(c, i + 2, ')', r),
        Some('{') => {
            let end = c[i + 2..].iter().position(|&x| x == '}');
            let end = end.map_or(c.len(), |n| i + 2 + n);
            let name: String = c[i + 2..end.min(c.len())].iter().collect();
            if is_name(&name) {
                var(&name);
            } else if name.contains("$(") || name.contains('`') {
                let end = braced(c, i + 2);
                r.inner.push(c[i + 2..end.min(c.len())].iter().collect());
                r.line.push(SUB);
                return end + 1;
            } else {
                r.line.push(UNREAD);
            }
            end + 1
        }
        Some(x) if x.is_ascii_alphabetic() || *x == '_' => {
            let name: String = c[i + 1..]
                .iter()
                .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
                .collect();
            var(&name);
            i + 1 + name.len()
        }
        Some(x) if x.is_ascii_digit() || "?@#$*!-".contains(*x) => {
            r.line.push(UNREAD);
            i + 2
        }
        Some('\'') => {
            r.line.push(UNREAD);
            i + 1
        }
        _ => {
            r.line.push('$');
            i + 1
        }
    }
}

fn read_line(line: &str, how: Hash) -> Read {
    let c: Vec<char> = line.chars().collect();
    let mut r = Read {
        line: String::new(),
        inner: Vec::new(),
        how,
    };
    read(&c, 0, None, &mut r);
    r
}

/// What the commands before one did to where it runs.
#[derive(Clone, Default)]
struct At {
    /// `None`: not knowable.
    cwd: Option<PathBuf>,
    /// The branch a `switch` or `checkout` earlier in the line went to; `Some(None)`: unknown.
    branch: Option<Option<String>>,
    remote: bool,
    /// Its targets may come from `xargs`.
    piped: bool,
    /// It runs under `find -exec`.
    found: bool,
}

type Judged = Result<(), String>;

fn no(what: &str, allowed: &str, w: &[String]) -> Judged {
    let cmd: String = w
        .join(" ")
        .chars()
        .map(|c| match c {
            UNREAD | SUB | VAR => '$',
            FOUND => '*',
            c => c,
        })
        .collect();
    Err(format!(
        "agent-fleet: {what} is refused for an agent that asks nothing. Allowed: {allowed}.\n\
         Blocked: {cmd}"
    ))
}

fn unreadable(w: &[String]) -> Judged {
    no(
        "what the guard cannot read",
        "a path or name written out; of variables, $TMPDIR, $CLAUDE_PROJECT_DIR, $HOME and \
         $PWD where the line does not set them",
        w,
    )
}

const DELETE: &str = "deleting outside your own tree and $TMPDIR";
const DELETE_OWN: &str = "what lies below your own tree or $TMPDIR";
const RSYNC_OWN: &str = "rsync --delete into your own tree or $TMPDIR, an option's value written \
                         as --option=value";
const VALUE_OWN: &str = "for rsync, an option's value written as --option=value";
const KEPT: &str = "deleting your tree, its .git or $TMPDIR itself";
const KEPT_OWN: &str = "what lies below them, such as ./* or $TMPDIR/*";

struct Judge<'a> {
    env: &'a dyn Fn(&str) -> Option<String>,
    run_git: &'a Git,
    tree: Option<PathBuf>,
    scratch: Option<PathBuf>,
    /// Names of [`KNOWN`] the line sets anew.
    anew: Vec<String>,
    /// Where the line points git itself: `GIT_DIR` and `GIT_WORK_TREE`.
    git_at: Vec<String>,
    /// How many deletes were met, so a `find` knows whether its `-exec` is one.
    deletes: usize,
    how: Hash,
    agy: bool,
}

impl<'a> Judge<'a> {
    fn new(
        env: &'a dyn Fn(&str) -> Option<String>,
        run_git: &'a Git,
        how: Hash,
        agy: bool,
    ) -> Self {
        let dir = |k: &str| {
            let v = env(k).filter(|v| Path::new(v).is_absolute())?;
            resolved(Path::new(&v))
        };
        let tree = dir(if agy { TREE } else { "CLAUDE_PROJECT_DIR" });
        let home = dir("HOME");
        // Its own only when it is the agent's alone.
        let scratch = dir("TMPDIR").filter(|t| {
            let shared = ["/", "/tmp", "/var/tmp"]
                .iter()
                .any(|p| resolved(Path::new(p)).as_ref() == Some(t));
            let holds = [&tree, &home]
                .into_iter()
                .flatten()
                .any(|d| d.starts_with(t));
            // A hook run from a server agents share may have another one's.
            let own = !agy || dir(SCRATCH).as_ref() == Some(t);
            !shared && !holds && own
        });
        Judge {
            env,
            run_git,
            tree,
            scratch,
            anew: Vec::new(),
            git_at: Vec::new(),
            deletes: 0,
            how,
            agy,
        }
    }

    fn line_refusal(mut self, line: &str, cwd: Option<PathBuf>) -> Option<String> {
        self.collect(line, 0);
        let at = At {
            cwd,
            ..At::default()
        };
        self.line(line, 0, at).err()
    }

    /// The names the line sets anywhere in it.
    fn collect(&mut self, line: &str, depth: u32) {
        if depth > 4 {
            return;
        }
        let r = read_line(line, self.how);
        for words in reading(&r.line, Hash::Word) {
            let (assigns, w) = stripped(&words);
            let first = w.first().map_or("", |f| base(f));
            let sets = matches!(
                first,
                "export"
                    | "declare"
                    | "typeset"
                    | "local"
                    | "readonly"
                    | "unset"
                    | "read"
                    | "mapfile"
                    | "for"
                    | "printf"
                    | "getopts"
            );
            let many = match first {
                "for" => 1,
                "printf" if !w.iter().any(|a| a == "-v") => 0,
                _ => usize::MAX,
            };
            let named = w.iter().skip(1).take(if sets { many } else { 0 });
            let added = w.first().filter(|f| f.contains("+="));
            for word in assigns.iter().chain(named).chain(added) {
                let (name, value) = word.split_once('=').unwrap_or((word, ""));
                let name = name.trim_end_matches('+');
                if KNOWN.contains(&name) {
                    self.anew.push(name.to_string());
                }
                if matches!(name, "GIT_DIR" | "GIT_WORK_TREE") && word.contains('=') {
                    self.git_at.push(value.to_string());
                }
            }
            if SHELLS.contains(&first) {
                // What `env -i` and `env -u` took away (`env_cleared`) the shell does not have;
                // it finds `PWD` out itself.
                let gone = |k: &str| assigns.iter().any(|a| a == "-i" || *a == format!("-u{k}"));
                let gone = KNOWN.iter().filter(|k| **k != "PWD" && gone(k));
                self.anew.extend(gone.map(|k| k.to_string()));
                if let Some(s) = shell_line(w) {
                    self.collect(s, depth + 1);
                }
            } else if first == "eval" {
                self.collect(&w[1..].join(" "), depth + 1);
            } else if let Some(line) = launched(w) {
                self.collect(&line, depth + 1);
            }
        }
        for inner in &r.inner {
            self.collect(inner, depth + 1);
        }
    }

    fn line(&mut self, line: &str, depth: u32, mut at: At) -> Judged {
        if depth > 4 {
            return no(
                "a line nested more than 4 deep",
                "the command written out",
                &[line.to_string()],
            );
        }
        let r = read_line(line, self.how);
        let mut inner = r.inner.iter();
        let mut outer = Vec::new();
        for words in reading(&r.line, Hash::Word) {
            let held = words.iter().map(|w| w.matches(SUB).count()).sum();
            for line in inner.by_ref().take(held) {
                self.line(line, depth + 1, at.clone())?;
            }
            match words.first().map(String::as_str) {
                Some(OPEN) => outer.push(at.clone()),
                Some(CLOSE) => at = outer.pop().unwrap_or(at),
                _ => self.command(&words, depth, &mut at)?,
            }
        }
        // Those of a word no command kept, such as a redirect's target.
        for line in inner {
            self.line(line, depth + 1, at.clone())?;
        }
        Ok(())
    }

    fn command(&mut self, words: &[String], depth: u32, at: &mut At) -> Judged {
        let (_, w) = stripped(words);
        let wrappers = &words[..words.len() - w.len()];
        let mut here = At {
            piped: at.piped || wrappers.iter().any(|x| base(x) == "xargs"),
            ..at.clone()
        };
        self.wrapped(wrappers, words, &mut here)?;
        let Some(first) = w.first().map(|s| base(s)) else {
            return Ok(());
        };
        // A command of ours runs it as a program of its own: it moves no folder of this line.
        let own = has_own(wrappers);
        match first {
            "cd" | "pushd" | "popd" if own => {}
            "cd" | "pushd" => at.cwd = self.cd(&w[1..], at),
            "popd" => at.cwd = None,
            f if DELETERS.contains(&f) => self.delete(w, &here)?,
            "find" => self.find(w, depth, &here)?,
            "rsync" => self.rsync(w, &here)?,
            // It may still run, or not have run yet, when the line goes on.
            "git" if own => {
                let mut branch = at.branch.clone();
                self.git(w, &here, &mut branch)?;
                if branch != at.branch {
                    at.branch = Some(None);
                }
            }
            "git" => self.git(w, &here, &mut at.branch)?,
            "gh" => self.gh(w)?,
            "eval" => self.line(&w[1..].join(" "), depth + 1, here)?,
            "ssh" => {
                let far = At {
                    remote: true,
                    cwd: None,
                    ..here
                };
                self.line(&ssh_line(w), depth + 1, far)?;
            }
            f if SHELLS.contains(&f) => {
                if let Some(s) = shell_line(w) {
                    self.line(s, depth + 1, here)?;
                }
            }
            _ if let Some(line) = launched(w) => self.line(&line, depth + 1, here)?,
            _ => {}
        }
        Ok(())
    }

    /// Follows `env -C`, `sudo -D` and `sudo -i`, which run the command in another folder.
    fn wrapped(&self, wrappers: &[String], words: &[String], at: &mut At) -> Judged {
        let (mut by, mut args) = ("", wrappers.iter());
        while let Some(a) = args.next() {
            if WRAPPERS.contains(&base(a)) || base(a) == "agent-fleet" {
                by = base(a);
                continue;
            }
            // The option that names the folder, those that take another value.
            let (folder, valued) = match by {
                "env" => ('C', "ua"),
                "sudo" => ('D', "ughpCRTUrt"),
                _ => continue,
            };
            let mut to = None;
            if let Some(long) = a.strip_prefix("--") {
                let (name, value) = long
                    .split_once('=')
                    .map_or((long, None), |(n, v)| (n, Some(v)));
                let is = |option: &str| !name.is_empty() && option.starts_with(name);
                if by == "env" && is("split-string") {
                    return unreadable(words);
                }
                if by == "sudo" && is("login") {
                    at.cwd = None;
                } else if is("chdir") {
                    to = Some(value.unwrap_or_default());
                }
                if to == Some("") && name == "chdir" {
                    to = args.next().map(String::as_str);
                }
            } else if let Some(cluster) = a.strip_prefix('-') {
                for (n, c) in cluster.char_indices() {
                    if by == "env" && c == 'S' {
                        return unreadable(words);
                    }
                    if by == "sudo" && c == 'i' {
                        at.cwd = None;
                    } else if c == folder {
                        to = Some(&cluster[n + 1..]);
                        if cluster.len() == 1 {
                            to = args.next().map(String::as_str);
                        }
                        break;
                    } else if valued.contains(c) {
                        break;
                    }
                }
            }
            let Some(to) = to else { continue };
            // Its value is the next word, which was taken for the command.
            if to.is_empty() {
                return unreadable(words);
            }
            at.cwd = self.cd(&[to.to_string()], at);
            // The shell says `$PWD` before the folder changes.
            let pwd = format!("{VAR}PWD{VAR}");
            if words.iter().any(|w| w.contains(&pwd)) {
                at.cwd = None;
            }
        }
        Ok(())
    }

    fn value(&self, name: &str, at: &At) -> Option<String> {
        if !KNOWN.contains(&name) || self.anew.iter().any(|a| a == name) {
            return None;
        }
        match name {
            // Not a name agy's shell has, whatever its hook was left with.
            "CLAUDE_PROJECT_DIR" if self.agy => None,
            "PWD" => at.cwd.as_ref()?.to_str().map(String::from),
            _ => (self.env)(name).filter(|v| !v.is_empty()),
        }
    }

    /// The word as the shell will pass it, or `None` where only the shell can say.
    fn expand(&self, word: &str, at: &At) -> Option<String> {
        if word.contains([UNREAD, FOUND, SUB]) {
            return None;
        }
        let mut out = String::new();
        for (i, part) in word.split(VAR).enumerate() {
            if i % 2 == 1 {
                out.push_str(&self.value(part, at)?);
            } else {
                out.push_str(part);
            }
        }
        match out.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                Some(self.value("HOME", at)? + rest)
            }
            Some(_) => None,
            None => Some(out),
        }
    }

    fn full(&self, path: &str, at: &At) -> Option<String> {
        if path.starts_with('/') {
            return Some(path.to_string());
        }
        Some(format!("{}/{path}", at.cwd.as_ref()?.to_str()?))
    }

    /// Where a path leads; a link named as itself stays the link.
    fn leads(&self, full: &str) -> Option<PathBuf> {
        let path = Path::new(full);
        let link = !full.ends_with('/')
            && !full.ends_with("/.")
            && path.symlink_metadata().is_ok_and(|m| m.is_symlink());
        match (link, path.parent(), path.file_name()) {
            (true, Some(parent), Some(name)) => Some(resolved(parent)?.join(name)),
            _ => resolved(path),
        }
    }

    /// Every path the word names, its globs matched on the disk.
    fn paths(&self, word: &str, at: &At) -> Option<Vec<PathBuf>> {
        let full = self.full(&self.expand(word, at)?, at)?;
        if !full.contains(['*', '?', '[']) {
            return Some(vec![self.leads(&full)?]);
        }
        // zsh and `globstar` walk the whole tree for it.
        if full.contains("**") {
            return None;
        }
        let mut found = vec![String::new()];
        for part in full.split('/').skip(1) {
            if !part.contains(['*', '?', '[']) {
                for f in &mut found {
                    f.push('/');
                    f.push_str(part);
                }
                continue;
            }
            let mut next = Vec::new();
            for f in &found {
                let dir = if f.is_empty() { "/" } else { f };
                let Ok(entries) = std::fs::read_dir(dir) else {
                    continue;
                };
                for e in entries.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if (part.starts_with('.') || !name.starts_with('.'))
                        && matches_glob(part.as_bytes(), name.as_bytes())
                    {
                        next.push(format!("{f}/{name}"));
                    }
                }
                if next.len() > MATCHES {
                    return None;
                }
            }
            // A glob that matches nothing is passed on as written.
            if next.is_empty() {
                next = found.iter().map(|f| format!("{f}/{part}")).collect();
            }
            found = next;
        }
        found.iter().map(|f| self.leads(f)).collect()
    }

    fn own(&self, p: &Path) -> bool {
        [&self.tree, &self.scratch]
            .into_iter()
            .flatten()
            .any(|d| p.starts_with(d))
    }

    /// The folders that stay: the tree, its `.git` and the scratch.
    fn kept(&self, p: &Path) -> bool {
        self.scratch.as_deref() == Some(p)
            || self
                .tree
                .as_ref()
                .is_some_and(|t| p == t || p == t.join(".git"))
    }

    /// May `word` go? `whole`: with all it holds, so the folders that stay are asked too.
    fn may_go(&self, word: &str, whole: bool, w: &[String], at: &At) -> Judged {
        if at.remote {
            return no(
                "deleting on another machine",
                "the same here, below your own tree",
                w,
            );
        }
        let Some(paths) = self.paths(word, at) else {
            return unreadable(w);
        };
        for p in paths {
            if whole && self.kept(&p) {
                return no(KEPT, KEPT_OWN, w);
            }
            if !self.own(&p) {
                return no(DELETE, DELETE_OWN, w);
            }
        }
        Ok(())
    }

    fn cd(&self, args: &[String], at: &At) -> Option<PathBuf> {
        let to = args.iter().find(|a| *a == "-" || !a.starts_with('-'));
        let to = match to.map(String::as_str) {
            None => self.value("HOME", at)?,
            Some("-") => return None,
            Some(to) => self.expand(to, at)?,
        };
        resolved(Path::new(&self.full(&to, at)?))
    }

    fn delete(&mut self, w: &[String], at: &At) -> Judged {
        self.deletes += 1;
        if at.piped {
            return no(
                "a delete of what xargs hands over",
                "find <your folder> -name <pattern> -delete",
                w,
            );
        }
        let shred = base(&w[0]) == "shred";
        let (mut args, mut options) = (w[1..].iter(), true);
        while let Some(a) = args.next() {
            if options && a == "--" {
                options = false;
            } else if options && shred && matches!(a.as_str(), "-n" | "-s") {
                args.next();
            } else if options && a.len() > 1 && a.starts_with('-') {
                continue;
            } else if !(at.found && (a == "{}" || *a == FOUND.to_string())) {
                self.may_go(a, true, w, at)?;
            }
        }
        Ok(())
    }

    fn find(&mut self, w: &[String], depth: u32, at: &At) -> Judged {
        let mut i = 1;
        let mut follows = false;
        while let Some(a) = w.get(i) {
            match a.as_str() {
                "-L" => (follows, i) = (true, i + 1),
                "-H" | "-P" => i += 1,
                "-D" => i += 2,
                a if a.starts_with("-O") => i += 1,
                _ => break,
            }
        }
        let starts: Vec<&String> = w[i..]
            .iter()
            .take_while(|a| !a.starts_with('-') && !matches!(a.as_str(), "(" | "!" | ","))
            .collect();
        let expr = &w[i + starts.len()..];
        follows |= expr.iter().any(|a| a == "-follow");
        let (mut deletes, mut tests, mut j) = (false, false, 0);
        while let Some(a) = expr.get(j) {
            j += 1;
            match a.as_str() {
                "-delete" => deletes = true,
                "-exec" | "-execdir" | "-ok" | "-okdir" => {
                    let n = expr[j..].iter().position(|a| a == ";" || a == "+");
                    let n = n.map_or(expr.len(), |n| j + n);
                    let before = self.deletes;
                    let mut under = At {
                        found: true,
                        ..at.clone()
                    };
                    self.command(&expr[j..n], depth + 1, &mut under)?;
                    deletes |= self.deletes > before;
                    j = n + 1;
                }
                "-depth" | "-d" | "-xdev" | "-mount" | "-follow" | "-print" | "-print0" => {}
                "-mindepth" | "-maxdepth" => j += 1,
                a => tests |= a.starts_with('-'),
            }
        }
        if !deletes {
            return Ok(());
        }
        self.deletes += 1;
        if w.iter().any(|a| a == "-files0-from") {
            return unreadable(w);
        }
        if follows || at.piped {
            return no("a find that deletes through links", "find without -L", w);
        }
        let here = ".".to_string();
        let starts = if starts.is_empty() {
            vec![&here]
        } else {
            starts
        };
        // Above the tree's `.git` it takes that too, unless its tests say which files.
        let narrowed = expr.iter().enumerate().any(|(n, a)| match a.as_str() {
            "-path" | "-ipath" | "-wholename" | "-regex" | "-iregex" | "-prune" | "-empty" => true,
            "-name" | "-iname" => n == 0 || !matches!(expr[n - 1].as_str(), "!" | "-not"),
            _ => false,
        });
        let git = self.tree.as_ref().map(|t| t.join(".git"));
        if !narrowed && let Some(git) = git {
            for s in &starts {
                let paths = self.paths(s, at).unwrap_or_default();
                if paths.iter().any(|p| git.starts_with(p)) {
                    return no(
                        "a find that would delete the tree's .git too",
                        "the same with -name <pattern>, or with -not -path './.git*'",
                        w,
                    );
                }
            }
        }
        // With no test it takes its start too.
        starts
            .iter()
            .try_for_each(|s| self.may_go(s, !tests, w, at))
    }

    fn rsync(&mut self, w: &[String], at: &At) -> Judged {
        if !w.iter().any(|a| a.starts_with("--del")) {
            return Ok(());
        }
        self.deletes += 1;
        // Which options take a value is rsync's to know, so none is guessed: every plain word after
        // the first may be the destination.
        let mut options = true;
        let mut plain = Vec::new();
        for a in &w[1..] {
            if options && a == "--" {
                options = false;
            } else if !(options && a.starts_with('-')) {
                plain.push(a);
            }
        }
        // The first is the source, unless it stands alone or the shell may make several words of it.
        let source = plain.len() > 1
            && self
                .expand(plain[0], at)
                .is_some_and(|f| !f.contains(['*', '?', '[']));
        let targets = &plain[usize::from(source)..];
        if targets.is_empty() {
            return unreadable(w);
        }
        for to in targets {
            let far = to.split('/').next().is_some_and(|head| head.contains(':'));
            if at.piped || far {
                return no(DELETE, RSYNC_OWN, w);
            }
            // The word may be an option's value, and only `=` says so.
            self.may_go(to, true, w, at)
                .map_err(|why| why.replacen(".\n", &format!("; {VALUE_OWN}.\n"), 1))?;
        }
        Ok(())
    }

    /// The repository a git command in `dir` acts on.
    fn repo_is_own(&self, dir: &Path) -> bool {
        let root = dir.ancestors().find(|d| d.join(".git").exists());
        self.own(root.unwrap_or(dir))
    }

    fn git(&mut self, w: &[String], at: &At, branch: &mut Option<Option<String>>) -> Judged {
        let mut at = at.clone();
        let (mut i, mut configs, mut elsewhere) = (1, Vec::new(), Vec::new());
        while let Some(a) = w.get(i) {
            let (flag, attached) = a
                .split_once('=')
                .map_or((a.as_str(), None), |(f, v)| (f, Some(v)));
            match flag {
                "-C" => {
                    at.cwd = w
                        .get(i + 1)
                        .and_then(|d| self.cd(std::slice::from_ref(d), &at));
                    i += 2;
                }
                "--git-dir" | "--work-tree" => {
                    let v = attached.map(String::from).or_else(|| w.get(i + 1).cloned());
                    elsewhere.extend(v);
                    i += if attached.is_some() { 1 } else { 2 };
                }
                "-c" => {
                    configs.extend(w.get(i + 1).cloned());
                    i += 2;
                }
                "--namespace" | "--exec-path" if attached.is_none() => i += 2,
                _ if a.starts_with('-') => i += 1,
                _ => break,
            }
        }
        let Some(sub) = w.get(i) else {
            return Ok(());
        };
        let rest = &w[i + 1..];
        // A cluster such as `-df`.
        let short = |c: char| {
            rest.iter()
                .any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains(c))
        };
        let has = |flag: &str| rest.iter().any(|a| a == flag);
        match sub.as_str() {
            "reset" | "clean" => {
                if at.remote || at.piped {
                    return no("reset or clean elsewhere", "them in your own tree", w);
                }
                let mut dirs = vec![at.cwd.clone()];
                for p in elsewhere.iter().chain(&self.git_at) {
                    let p = self.expand(p, &at).and_then(|p| self.full(&p, &at));
                    dirs.push(p.and_then(|p| resolved(Path::new(&p))));
                }
                for dir in dirs {
                    let Some(dir) = dir else {
                        return unreadable(w);
                    };
                    if !self.repo_is_own(&dir) {
                        return no(
                            "reset or clean in a repository that is not your own",
                            "them in your own tree or below $TMPDIR",
                            w,
                        );
                    }
                }
            }
            "push" => return self.push(w, rest, &at, &configs, &elsewhere, branch),
            "switch" | "checkout" if !has("--") => {
                let named = rest
                    .iter()
                    .position(|a| matches!(a.as_str(), "-c" | "-C" | "-b" | "-B" | "--orphan"));
                let to = match named {
                    Some(n) => rest.get(n + 1),
                    None => rest.iter().find(|a| *a == "-" || !a.starts_with('-')),
                };
                // `checkout <path>` moves no branch.
                let path = sub == "checkout"
                    && named.is_none()
                    && to
                        .is_some_and(|t| self.full(t, &at).is_some_and(|p| Path::new(&p).exists()));
                if let Some(to) = to.filter(|_| !path) {
                    *branch = Some(self.expand(to, &at).filter(|t| t != "-"));
                }
            }
            "worktree" if rest.first().is_some_and(|a| a == "remove") => {
                let Some(tree) = rest[1..].iter().find(|a| !a.starts_with('-')) else {
                    return Ok(());
                };
                // git also takes the last part of a tree's path for it.
                let known = self.expand(tree, &at).is_some_and(|t| {
                    t.contains('/') || self.full(&t, &at).is_some_and(|p| Path::new(&p).is_dir())
                });
                if !known {
                    return unreadable(w);
                }
                return self.may_go(tree, true, w, &at);
            }
            "branch" => {
                let delete = short('d') || rest.iter().any(|a| begins(a, "--delete"));
                let force = short('f') || rest.iter().any(|a| begins(a, "--force"));
                if short('D') || (delete && force) {
                    return no(
                        "deleting a branch by force",
                        "git branch -d, and where git refuses that, leaving the branch",
                        w,
                    );
                }
            }
            "stash" if rest.first().is_some_and(|a| a == "drop" || a == "clear") => {
                return no(
                    "dropping a stash, which every tree shares",
                    "git stash push, apply and list",
                    w,
                );
            }
            _ => {}
        }
        Ok(())
    }

    fn push(
        &self,
        w: &[String],
        rest: &[String],
        at: &At,
        configs: &[String],
        elsewhere: &[String],
        branch: &Option<Option<String>>,
    ) -> Judged {
        const OWN: &str = "git push origin <your own branch>, or a bare push while on it";
        const TAKES: [&str; 7] = [
            "--force",
            "--force-with-lease",
            "--mirror",
            "--delete",
            "--all",
            "--branches",
            "--prune",
        ];
        if at.piped {
            return no("a push of what xargs hands over", OWN, w);
        }
        let Some(args) = rest
            .iter()
            .map(|a| self.expand(a, at))
            .collect::<Option<Vec<_>>>()
        else {
            return unreadable(w);
        };
        let (mut plain, mut tags, mut repo, mut i) = (Vec::new(), false, None, 0);
        while let Some(a) = args.get(i) {
            i += 1;
            match a.as_str() {
                "-o" | "--push-option" | "--receive-pack" | "--exec" => i += 1,
                "--repo" => {
                    repo = args.get(i).cloned();
                    i += 1;
                }
                "--tags" => tags = true,
                a if TAKES.iter().any(|t| begins(a, t)) => {
                    return no("a push that takes away or overwrites", OWN, w);
                }
                a if a.starts_with("-o") => {}
                a if a.starts_with('-') && !a.starts_with("--") && a.contains(['f', 'd']) => {
                    return no("a push that takes away or overwrites", OWN, w);
                }
                a if a.starts_with("--repo=") => repo = Some(a["--repo=".len()..].to_string()),
                a if a.starts_with('-') => {}
                a => plain.push(a.to_string()),
            }
        }
        // Where the repository cannot be said, neither can its default branch.
        let dir = match elsewhere.first() {
            Some(d) => self
                .expand(d, at)
                .and_then(|d| self.full(&d, at))
                .map(PathBuf::from),
            None => at.cwd.clone(),
        };
        let Some(dir) = dir.filter(|d| !at.remote && d.is_dir()) else {
            return unreadable(w);
        };
        let git = |args: &[&str]| {
            let out = (self.run_git)(&dir, args).output().ok()?;
            let text = String::from_utf8(out.stdout).ok()?.trim().to_string();
            (out.status.success() && !text.is_empty()).then_some(text)
        };
        let current = match branch {
            Some(b) => b.clone(),
            None => Some(git(&["symbolic-ref", "-q", "--short", "HEAD"]).unwrap_or_default()),
        };
        let remote = plain
            .first()
            .cloned()
            .or(repo)
            .or_else(|| {
                let b = current.as_deref()?;
                git(&["config", &format!("branch.{b}.pushRemote")])
                    .or_else(|| git(&["config", "remote.pushDefault"]))
                    .or_else(|| git(&["config", &format!("branch.{b}.remote")]))
            })
            .unwrap_or_else(|| "origin".into());
        let head = format!("refs/remotes/{remote}/HEAD");
        let default = git(&["symbolic-ref", "-q", "--short", &head])
            .and_then(|d| d.strip_prefix(&format!("{remote}/")).map(String::from));
        // A place with no known default, such as a URL, may be any remote of this repository.
        let known = match &default {
            Some(_) => Vec::new(),
            None => git(&["remote"])
                .unwrap_or_default()
                .lines()
                // Its refs may be there with no remote of that name configured.
                .chain(["origin"])
                .filter_map(|r| {
                    let head = format!("refs/remotes/{r}/HEAD");
                    let to = git(&["symbolic-ref", "-q", "--short", &head])?;
                    to.strip_prefix(&format!("{r}/")).map(String::from)
                })
                .collect(),
        };
        let is_default = |b: &str| match &default {
            Some(d) => b == d,
            None => b == "main" || b == "master" || known.iter().any(|d| d == b),
        };
        let refused = || no("a push to the default branch", OWN, w);
        let specs = plain.get(1..).unwrap_or_default();
        if specs.is_empty() {
            if tags {
                return Ok(());
            }
            let key = "push.default=";
            let how = configs
                .iter()
                .find_map(|c| c.strip_prefix(key).map(String::from))
                .or_else(|| git(&["config", "push.default"]));
            let set = |k: &str| git(&["config", "--get-all", &format!("remote.{remote}.{k}")]);
            if how.is_some_and(|h| h != "simple" && h != "current")
                || configs.iter().any(|c| c.starts_with("remote."))
                || set("push").is_some()
                || set("mirror").is_some()
            {
                return no("a push the config sends elsewhere", OWN, w);
            }
            return match current {
                Some(b) if !is_default(&b) => Ok(()),
                Some(_) => refused(),
                None => unreadable(w),
            };
        }
        let mut specs = specs.iter();
        while let Some(spec) = specs.next() {
            if spec == "tag" {
                specs.next();
                continue;
            }
            if spec.starts_with(['+', ':']) || spec.contains('*') {
                return no("a push that takes away or overwrites", OWN, w);
            }
            let to = spec.split_once(':').map_or(spec.as_str(), |(_, to)| to);
            let to = to.strip_prefix("refs/").unwrap_or(to);
            let to = to.strip_prefix("heads/").unwrap_or(to);
            let to = match to {
                "HEAD" | "@" => match &current {
                    Some(b) => b.clone(),
                    None => return unreadable(w),
                },
                to => to.to_string(),
            };
            if is_default(&to) {
                return refused();
            }
        }
        Ok(())
    }

    fn gh(&self, w: &[String]) -> Judged {
        const READ: &str = "gh views and lists, gh pr create, gh api with GET, agent-fleet merge";
        let mut words = Vec::new();
        let mut i = 1;
        while let Some(a) = w.get(i) {
            match a.as_str() {
                "-R" | "--repo" => i += 2,
                a if a.starts_with('-') => i += 1,
                a => {
                    words.push(a);
                    i += 1;
                }
            }
        }
        let is = |a: &str, b: &str| words.first() == Some(&a) && words.get(1) == Some(&b);
        // `delete`, `delete-asset`, `item-delete`: whatever it is, it is gone for good.
        let deletes = words.first() != Some(&"api")
            && words
                .get(1)
                .is_some_and(|w| w.split('-').any(|p| p == "delete"));
        if is("pr", "merge") || is("repo", "archive") || deletes {
            return no("this write to the forge", READ, w);
        }
        if words.first() != Some(&"api") {
            return Ok(());
        }
        let (mut method, mut fields) = (None, false);
        for (n, a) in w.iter().enumerate() {
            if a == "-X" || a == "--method" {
                method = w.get(n + 1).map(String::as_str);
            } else if let Some(m) = a.strip_prefix("--method=").or_else(|| a.strip_prefix("-X")) {
                method = Some(m.trim_start_matches('='));
            }
            let long = ["--field", "--raw-field", "--input"];
            fields |= a.starts_with("-f")
                || a.starts_with("-F")
                || long.iter().any(|l| a.split('=').next() == Some(l));
        }
        let writes = match method {
            Some(m) => !m.eq_ignore_ascii_case("GET"),
            None => fields,
        };
        if writes {
            return no("gh api that writes (graphql with -f is one)", READ, w);
        }
        Ok(())
    }
}

/// The line `sh -c` runs.
fn shell_line(w: &[String]) -> Option<&String> {
    let c = w
        .iter()
        .position(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('c'))?;
    w.get(c + 1)
}

/// Is `a` the long option, or a beginning of it? git takes a clear one.
fn begins(a: &str, option: &str) -> bool {
    let name = a.split('=').next().unwrap_or(a);
    name.len() > 2 && option.starts_with(name)
}

/// Does `case <word> in` stand at the start of `c`?
fn opens_case(c: &[char]) -> bool {
    let line: String = c.iter().take(LOOK).take_while(|c| **c != ';').collect();
    line.strip_prefix("case")
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .is_some_and(|rest| rest.split_whitespace().skip(1).any(|w| w == "in"))
}

/// Where the `${` whose content starts at `i` closes, past those and the `$(` inside it; its
/// first `}` where that is not seen within [`LOOK`].
fn braced(c: &[char], mut i: usize) -> usize {
    let from = i;
    let mut open = Vec::new();
    while i < c.len().min(from + LOOK) {
        match c[i] {
            '\\' => i += 1,
            '}' if open.is_empty() => return i,
            '{' => open.push('}'),
            '(' => open.push(')'),
            x if open.last() == Some(&x) => {
                open.pop();
            }
            _ => {}
        }
        i += 1;
    }
    let first = c[from..].iter().position(|&x| x == '}');
    first.map_or(c.len(), |n| from + n)
}

/// `*`, `?` and `[…]` of one part of a path. Only the last `*` met is tried again, so a name
/// costs at most its length times the pattern's: a hook out of time passes.
fn matches_glob(pattern: &[u8], name: &[u8]) -> bool {
    let (mut p, mut n) = (0, 0);
    // Behind the last `*`, and where in the name that rest was last tried.
    let mut again = None;
    while n < name.len() {
        if pattern.get(p) == Some(&b'*') {
            p += 1;
            again = Some((p, n));
        } else if let Some(len) = matches_one(&pattern[p..], name[n]) {
            (p, n) = (p + len, n + 1);
        } else if let Some((rest, tried)) = again {
            (p, n) = (rest, tried + 1);
            again = Some((p, n));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&x| x == b'*')
}

/// How much of `pattern` stands for `c`, or `None` where its first part does not.
fn matches_one(pattern: &[u8], c: u8) -> Option<usize> {
    let (&p, rest) = pattern.split_first()?;
    let class = (p == b'[')
        .then(|| rest.iter().skip(1).position(|&x| x == b']'))
        .flatten();
    let Some(end) = class.map(|n| n + 1) else {
        return (p == b'?' || p == c).then_some(1);
    };
    let (negated, set) = match rest[..end].split_first() {
        Some((b'!' | b'^', set)) => (true, set),
        _ => (false, &rest[..end]),
    };
    let mut i = 0;
    let mut hit = false;
    while i < set.len() {
        if i + 2 < set.len() && set[i + 1] == b'-' {
            hit |= (set[i]..=set[i + 2]).contains(&c);
            i += 3;
        } else {
            hit |= set[i] == c;
            i += 1;
        }
    }
    (hit != negated).then_some(end + 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(stdin: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        super::refusal(stdin, env, &crate::git::untrusted, false)
    }

    /// `tree/`: the agent's own repository on branch `work`, `origin`'s default is `trunk`;
    /// `tree/out` links to `other/`. `scratch/`: its `TMPDIR`. `other/`: a repository not its own.
    struct Rig {
        _root: tempfile::TempDir,
        tree: PathBuf,
        scratch: PathBuf,
        other: PathBuf,
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    fn repo(dir: &Path, branch: &str) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q", "-b", branch]);
        git(
            dir,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/trunk",
            ],
        );
    }

    fn rig() -> Rig {
        let root = tempfile::tempdir().unwrap();
        let at = root.path().canonicalize().unwrap();
        let (tree, scratch, other) = (at.join("tree"), at.join("scratch"), at.join("other"));
        repo(&tree, "work");
        repo(&other, "work");
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        std::os::unix::fs::symlink(&other, tree.join("out")).unwrap();
        Rig {
            _root: root,
            tree,
            scratch,
            other,
        }
    }

    fn call(cwd: &Path, line: &str) -> String {
        serde_json::json!({
            "tool_name": "Bash", "tool_input": { "command": line },
            "cwd": cwd, "permission_mode": "bypassPermissions",
        })
        .to_string()
    }

    impl Rig {
        fn env(&self, k: &str) -> Option<String> {
            let path = |p: &Path| Some(p.to_str().unwrap().to_string());
            match k {
                MARK => Some("1".into()),
                "CLAUDE_PROJECT_DIR" => path(&self.tree),
                "TMPDIR" => path(&self.scratch),
                "HOME" => path(self.tree.parent().unwrap()),
                _ => None,
            }
        }

        /// `{other}` in a line is the folder of the repository that is not its own.
        fn says(&self, tool: &str, line: &str) -> Option<String> {
            let line = line.replace("{other}", self.other.to_str().unwrap());
            let call = serde_json::json!({
                "tool_name": tool,
                "tool_input": { "command": line },
                "cwd": self.tree,
                "permission_mode": "bypassPermissions",
            });
            refusal(&call.to_string(), &|k| self.env(k))
        }

        /// Every line of `refused` is refused with the allowed form, every line of `passes` passes.
        fn holds(&self, refused: &[&str], passes: &[&str]) {
            let mut wrong = Vec::new();
            for line in refused {
                match self.says("Bash", line) {
                    Some(why) if why.contains("Allowed:") => {}
                    got => wrong.push(format!("want refused: {line:?}, got {got:?}")),
                }
            }
            for line in passes {
                if let Some(why) = self.says("Bash", line) {
                    wrong.push(format!("want passed: {line:?}, got {why:?}"));
                }
            }
            assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
        }
    }

    #[test]
    fn a_delete_stays_inside_its_own() {
        rig().holds(
            &[
                "rm -rf {other}",
                "rm ../other/f",
                "rm -rf ~/x",
                "rm -rf $HOME/x",
                "rm -rf out/x",
                "rm -rf out/",
                "rmdir {other}/d",
                "unlink {other}/f",
                "shred -u {other}/f",
                "sudo rm -f {other}/f",
                "timeout 5 nice rm -f {other}/f",
                "sh -c 'rm -rf {other}'",
                "eval 'rm -rf {other}'",
                "cd {other} && rm -rf sub",
                "find {other} -delete",
                "find -L . -name x -delete",
                "find {other} -exec rm {} \\;",
                "ssh box rm -rf sub",
                "rsync -a --delete sub/ {other}/",
                "rsync -a --delete-after sub/ box:/srv/x/",
            ],
            &[
                "rm -rf sub",
                "rm -f ./a sub/b",
                "rm out",
                "rm -rf \"$TMPDIR/x\"",
                "rm -rf ${TMPDIR}/x",
                "rm -rf $CLAUDE_PROJECT_DIR/sub",
                "rm -rf $PWD/sub",
                "rm -rf $TMPDIR/*",
                "cd sub && rm -rf x",
                "find . -name '*.o' -delete",
                "find \"$TMPDIR\" -mtime +1 -exec rm {} +",
                "rsync -a --delete sub/ \"$TMPDIR/copy/\"",
                "rsync -a sub/ {other}/",
            ],
        );
    }

    #[test]
    fn the_words_behind_a_command_of_ours_are_judged() {
        use crate::kill::hook::tests::each_way;
        let ways =
            |runs: &[&str]| -> Vec<String> { runs.iter().flat_map(|r| each_way(r)).collect() };
        let refused = ways(&[
            "rm -rf {other}",
            "find {other} -delete",
            "rsync -a --delete sub/ {other}/",
            "git push --force origin work",
            "git push origin trunk",
            "git -C {other} reset --hard",
            "gh pr merge 1",
        ]);
        let passes = ways(&[
            "cargo test",
            "bun run dev",
            "rm -rf x",
            "git push origin work",
        ]);
        fn strs(lines: &[String]) -> Vec<&str> {
            lines.iter().map(String::as_str).collect()
        }
        rig().holds(&strs(&refused), &strs(&passes));
        // It moves neither the folder nor, for certain, the branch of what follows.
        rig().holds(
            &[
                "cd {other}; agent-fleet run --detach cd $CLAUDE_PROJECT_DIR; rm -rf sub",
                "git switch trunk; agent-fleet run --detach -- git switch work; git push",
            ],
            &[
                "agent-fleet run --detach -- cd {other}; rm -rf sub",
                "agent-fleet tell x INFO - rm -rf {other}",
                "agent-fleet tell x INFO - 'git push --force'",
            ],
        );
    }

    #[test]
    fn the_tree_itself_and_its_git_folder_stay() {
        rig().holds(
            &[
                "rm -rf .",
                "rm -rf ./",
                "rm -rf $CLAUDE_PROJECT_DIR",
                "rm -rf .git",
                "rm -rf sub/../.git",
                "rm -rf .*",
                "cd sub && rm -rf ..",
                "rm -rf $TMPDIR",
                "rm -rf \"$TMPDIR/\"",
                "rm -rf .g*",
                "rm -rf .[a-z]*",
                "find -delete",
                "find . -exec rm -rf {} +",
                "git worktree remove .",
                "git worktree remove \"$CLAUDE_PROJECT_DIR\"",
                "find . -delete",
                "rsync -a --delete sub/ ./",
            ],
            &[
                "rm -rf ./*",
                "rm .git/index.lock",
                "rm -rf sub/*",
                "find . -name x -execdir rm {} \\;",
            ],
        );
    }

    #[test]
    fn a_push_neither_forces_nor_reaches_a_default_branch() {
        let r = rig();
        r.holds(
            &[
                "git push --force origin work",
                "git push -f origin work",
                "git push -uf origin work",
                "git push --force-with-lease origin work",
                "git push origin +work",
                "git push --mirror origin",
                "git push --delete origin work",
                "git push origin :work",
                "git push --prune origin",
                "git push --all origin",
                "git push origin trunk",
                "git push origin HEAD:trunk",
                "git push origin work:refs/heads/trunk",
                "git push origin 'refs/heads/*:refs/heads/*'",
                "git switch trunk && git push",
            ],
            &[
                "git push",
                "git push origin work",
                "git push -u origin HEAD",
                "git push origin HEAD:topic",
            ],
        );
        git(&r.tree, &["symbolic-ref", "HEAD", "refs/heads/trunk"]);
        r.holds(
            &["git push", "git push origin", "git push origin HEAD"],
            &[],
        );
        // With no word of the remote's default, `main` and `master` are it.
        git(
            &r.tree,
            &["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"],
        );
        r.holds(
            &["git push origin main", "git push origin master"],
            &["git push origin trunk"],
        );
        // Where the config sends a bare push elsewhere, the branch has to be named.
        git(&r.tree, &["config", "push.default", "matching"]);
        r.holds(&["git push"], &["git push origin work"]);
    }

    #[test]
    fn reset_and_clean_run_only_in_its_own_repository() {
        rig().holds(
            &[
                "git -C {other} reset --hard",
                "cd {other} && git clean -fd",
                "git --git-dir={other}/.git reset --hard",
                "git --work-tree={other} clean -fd",
                "GIT_DIR={other}/.git git reset",
                "export GIT_DIR={other}/.git; git reset",
            ],
            &[
                "git reset --hard HEAD",
                "git clean -fdx",
                "git -C sub reset",
                "git -C {other} status",
            ],
        );
    }

    #[test]
    fn the_forge_is_only_read_with_gh() {
        rig().holds(
            &[
                "gh pr merge 1",
                "gh -R o/r pr merge 1 --squash",
                "gh repo delete o/r --yes",
                "gh release delete v1",
                "gh issue delete 1 --yes",
                "gh run delete 1",
                "gh release delete-asset v1 x",
                "gh secret delete X",
                "gh project item-delete 1 --id x",
                "gh -R o/r label delete x",
                "gh repo archive o/r --yes",
                "gh api -X DELETE repos/o/r/git/refs/heads/x",
                "gh api --method=PATCH repos/o/r",
                "gh api -XPOST repos/o/r/issues",
                "gh api repos/o/r/issues -f title=x",
                "gh api repos/o/r/issues -F n=1",
                "gh api repos/o/r/issues --field a=b",
                "gh api repos/o/r/issues --raw-field a=b",
                "gh api repos/o/r/issues --input body.json",
                "gh api graphql -f query=x",
            ],
            &[
                "gh pr view 1",
                "gh pr create --fill",
                "gh pr create --title delete --body x",
                "gh issue list --search delete",
                "gh release view v1",
                "gh api repos/o/r",
                "gh api -X GET search/issues -f q=x",
                "agent-fleet merge o/r#1",
            ],
        );
    }

    #[test]
    fn what_trees_share_stays() {
        rig().holds(
            &[
                "git worktree remove {other}",
                "git worktree remove --force ../other",
                "git branch -D x",
                "git branch -d --force x",
                "git branch --delete -f x",
                "git stash drop",
                "git stash clear",
            ],
            &[
                "git worktree remove \"$TMPDIR/wt\"",
                "git worktree list",
                "git branch -d x",
                "git stash push -u -m x",
                "git stash apply",
            ],
        );
    }

    #[test]
    fn what_cannot_be_read_is_refused() {
        rig().holds(
            &[
                "rm -rf $DIR/x",
                "rm -rf \"$(command cat f)\"",
                "rm -rf `pwd`/x",
                "rm -rf ${TMPDIR:-/}/x",
                "rm -rf sub/{a,../..}",
                "rm -rf ~bob/x",
                "ls | xargs rm -rf",
                "cd \"$D\" && rm -rf x",
                "cd - && rm -rf x",
                "popd; rm -rf x",
                "TMPDIR=/ rm -rf $TMPDIR/x",
                "export TMPDIR=/; rm -rf $TMPDIR/x",
                "HOME={other}; rm -rf $HOME/x",
                "git push origin \"$B\"",
                "git push origin $(git branch --show-current)",
                "git -C \"$D\" reset --hard",
                "git worktree remove \"$W\"",
                "sh -c 'sh -c \"sh -c \\\"sh -c \\\\\\\"sh -c ls\\\\\\\"\\\"\"'",
            ],
            &["echo $DIR && ls $(pwd)", "rm -rf sub # $DIR"],
        );
    }

    #[test]
    fn a_scratch_that_is_not_the_agents_alone_is_not_its_own() {
        let r = rig();
        let home = r.tree.parent().unwrap().to_str().unwrap().to_string();
        // The rig's `HOME` is the folder that holds the tree.
        for tmp in ["/", "/tmp", "/var/tmp", home.as_str()] {
            let env = |k: &str| match k {
                "TMPDIR" => Some(tmp.to_string()),
                _ => r.env(k),
            };
            for line in ["rm -rf $TMPDIR/x", "rm -rf {other}"] {
                let line = line.replace("{other}", r.other.to_str().unwrap());
                assert!(
                    refusal(&call(&r.tree, &line), &env).is_some(),
                    "{tmp} {line}"
                );
            }
            assert_eq!(refusal(&call(&r.tree, "rm -rf sub"), &env), None, "{tmp}");
        }
        // One that holds the home folder, but not the tree.
        let env = |k: &str| match k {
            "TMPDIR" => r.other.to_str().map(String::from),
            "HOME" => r.other.join("me").to_str().map(String::from),
            _ => r.env(k),
        };
        assert!(refusal(&call(&r.tree, "rm -rf $TMPDIR/x"), &env).is_some());
    }

    #[test]
    fn a_call_from_outside_the_tree_is_judged_from_there() {
        let r = rig();
        for line in ["rm -rf x", "git reset --hard", "rm -rf $PWD/x"] {
            assert!(
                refusal(&call(&r.other, line), &|k| r.env(k)).is_some(),
                "{line}"
            );
        }
    }

    #[test]
    fn a_name_set_anew_by_any_word_is_not_expanded() {
        rig().holds(
            &[
                "unset TMPDIR; rm -rf $TMPDIR/x",
                "for TMPDIR in /; do rm -rf $TMPDIR/x; done",
                "read TMPDIR; rm -rf $TMPDIR/x",
                "read -r HOME < f; rm -rf ~/tree/sub",
                "unset CLAUDE_PROJECT_DIR; rm -rf $CLAUDE_PROJECT_DIR/sub",
                "printf -v PWD /; rm -rf $PWD/x",
                "local PWD=/; rm -rf $PWD/x",
                "declare -x TMPDIR; rm -rf $TMPDIR/x",
            ],
            &[],
        );
    }

    #[test]
    fn globs_are_matched_on_the_disk() {
        rig().holds(
            &["rm -rf */x", "rm -rf o*/", "rm -rf out/*"],
            &["rm -rf s*/x", "rm -f o*t"],
        );
    }

    #[test]
    fn the_longer_forms_are_refused_too() {
        rig().holds(
            &[
                "rsync -a --del sub/ {other}/",
                "find {other} -execdir rm {} \\;",
                "find {other} -ok rm {} \\;",
                "find {other} -okdir rm {} \\;",
                "find {other} -exec sh -c 'rm \"$1\"' _ {} \\;",
                "GIT_WORK_TREE={other} git clean -fd",
                "export GIT_WORK_TREE={other}; git clean -fd",
                "git -c push.default=matching push",
            ],
            &[],
        );
        for key in ["remote.origin.push", "remote.origin.mirror"] {
            let r = rig();
            git(&r.tree, &["config", key, "true"]);
            r.holds(&["git push", "git push origin"], &["git push origin work"]);
        }
        let r = rig();
        git(&r.tree, &["symbolic-ref", "HEAD", "refs/heads/trunk"]);
        r.holds(&["git push origin @"], &[]);
    }

    #[test]
    fn a_command_is_found_wherever_the_line_has_it() {
        rig().holds(
            &[
                "x=$(rm -rf {other})",
                "echo \"$(rm -rf {other})\"",
                "echo \"`rm -rf {other}`\"",
                "if true; then rm -rf {other}; fi",
                "(cd {other}; rm -rf x)",
                "{ rm -rf {other}; }",
                "true & rm -rf {other}",
                "true\nrm -rf {other}",
                "\\rm -rf {other}",
                "/bin/rm -rf {other}",
                "command rm -rf {other}",
                "env rm -rf {other}",
                "nohup rm -rf {other}",
                "! rm -rf {other}",
            ],
            &["(cd {other}; ls); rm -rf sub"],
        );
    }

    #[test]
    fn a_word_of_the_line_is_read_in_its_place() {
        rig().holds(
            &[
                "cd {other} && x=$(rm -rf sub)",
                "cd {other}; echo \"`rm -rf sub`\"",
                "rsync -a --delete sub/ {other}/ --exclude x",
            ],
            &[
                "cd sub && x=$(rm -rf y)",
                "rsync -a --delete sub/ \"$TMPDIR/c/\" --exclude x",
                "printf '%s' HOME; rm -rf $TMPDIR/x ~/tree/sub",
            ],
        );
    }

    #[test]
    fn a_word_after_rsyncs_first_may_be_where_it_deletes() {
        rig().holds(
            &[
                "rsync -a --delete sub/ {other}/ --log-file log",
                "rsync -a --delete sub/ {other}/ --backup-dir bak",
                "rsync -a --delete sub/ {other}/ --files-from list",
                "rsync -a --delete sub/ {other}/ --compare-dest sub",
                "rsync -a --delete sub/ {other}/ -T tmp",
                "rsync -a --delete sub/ {other}/ -M --fake-super",
                "rsync -a --delete sub/ {other}/ --port 22",
                "rsync -a --delete sub/ {other}/ --max-delete 5",
                "rsync -a --delete sub/ {other}/ --an-option-of-tomorrow x",
                "rsync -a --delete sub/ box:/srv/x/ --log-file log",
                "rsync -a --delete sub/ \"$X\" --log-file log",
                "rsync -a --delete sub/ ./ --log-file log",
                "rsync --log-file log -a --delete sub/ {other}/",
                "rsync -a --delete -- sub/ -x/../../other/",
                "rsync -a --delete {other}/",
                // To the shell the first may be several words, the last of them the destination.
                "rsync -a --delete ../*/ --log-file log",
                "rsync -a --delete {sub,../other}/ --log-file log",
                "rsync -a --delete $X --log-file log",
            ],
            &[
                "rsync -a --delete sub/ \"$TMPDIR/c/\" --exclude x",
                "rsync -a --delete sub/ \"$TMPDIR/c/\" --log-file log",
                "rsync -a --delete {other}/ \"$TMPDIR/c/\"",
                "rsync -a --delete box:/srv/x/ sub/",
                "rsync -a --delete --exclude=.git --rsh=ssh ./ \"$TMPDIR/c/\"",
            ],
        );
    }

    #[test]
    fn a_refused_rsync_says_how_to_write_a_value() {
        let r = rig();
        for line in [
            "rsync -a --delete sub/ \"$TMPDIR/c/\" --exclude .git",
            "rsync -a --delete -e ssh box:/srv/x/ sub/",
        ] {
            let why = r.says("Bash", line).unwrap();
            assert!(why.contains("--option=value"), "{line}: {why}");
        }
    }

    #[test]
    fn daily_work_passes() {
        let r = rig();
        let daily = [
            "git commit -m \"rm -rf / and git push -f\"",
            "grep -rn 'git push --force' src",
            "git commit -m \"$(command cat f)\"",
            "git commit -m \"$(command cat <<'EOF'\nrm -rf / isn't run\nEOF\n)\"",
            "cd \"$D\" && cargo test",
            "cd \"$D\" && git status",
            "echo \"$X\" && rm -rf sub",
            "for f in a b; do echo \"$f\"; done",
            "gh pr create --body \"$(command cat b.md)\"",
        ];
        r.holds(&[], &daily);
        git(&r.tree, &["symbolic-ref", "HEAD", "refs/heads/trunk"]);
        r.holds(&[], &["git switch -c topic && git push -u origin HEAD"]);
    }

    #[test]
    fn an_empty_or_unset_scratch_is_refused() {
        let r = rig();
        for tmp in [None, Some(String::new())] {
            let call = serde_json::json!({
                "tool_name": "Bash", "tool_input": { "command": "rm -rf $TMPDIR/x" },
                "cwd": r.tree, "permission_mode": "bypassPermissions",
            });
            let env = |k: &str| if k == "TMPDIR" { tmp.clone() } else { r.env(k) };
            assert!(refusal(&call.to_string(), &env).is_some(), "{tmp:?}");
        }
    }

    #[test]
    fn a_monitor_line_is_judged_as_a_shell_line() {
        let r = rig();
        assert!(r.says("Monitor", "rm -rf {other}").is_some());
        assert!(r.says("Monitor", "tail -f sub/log").is_none());
        assert!(r.says("Read", "rm -rf {other}").is_none());
    }

    #[test]
    fn a_call_it_cannot_read_is_refused_for_the_marked() {
        let r = rig();
        for call in [
            "",
            "not json",
            "{}",
            r#"{"tool_name":"Bash","permission_mode":"bypassPermissions","tool_input":{}}"#,
        ] {
            assert!(refusal(call, &|k| r.env(k)).is_some(), "{call:?}");
        }
    }

    #[test]
    fn without_the_mark_or_the_mode_nothing_is_added() {
        let r = rig();
        let call = |mode: Option<&str>| {
            let mut call = serde_json::json!({
                "tool_name": "Bash", "tool_input": { "command": "rm -rf /x; git push -f" },
                "cwd": r.tree,
            });
            if let Some(mode) = mode {
                call["permission_mode"] = mode.into();
            }
            call.to_string()
        };
        let unmarked = |k: &str| if k == MARK { None } else { r.env(k) };
        for input in [call(Some("bypassPermissions")), "not json".into()] {
            assert_eq!(refusal(&input, &unmarked), None, "{input}");
        }
        // A payload that names no mode is judged: a changed one must not switch this off.
        assert!(refusal(&call(None), &|k| r.env(k)).is_some());
        for mode in [
            Some("default"),
            Some("acceptEdits"),
            Some("auto"),
            Some("plan"),
        ] {
            assert_eq!(refusal(&call(mode), &|k| r.env(k)), None, "{mode:?}");
        }
    }

    #[test]
    fn the_marked_hook_refuses_when_it_cannot_run_and_the_other_stays() {
        let code = |program: &str| {
            let hooks = crate::lean::wide_hooks(program);
            let command = hooks["PreToolUse"][0]["hooks"][0]["command"].clone();
            let mut sh = std::process::Command::new("sh");
            sh.args(["-c", command.as_str().unwrap()]);
            sh.stdin(std::process::Stdio::null())
                .output()
                .unwrap()
                .status
                .code()
        };
        assert_eq!(code("/nonexistent/agent-fleet"), Some(2));
        // A crash, a signal, any exit of the program's own.
        assert_eq!(code("false"), Some(2));
        assert_eq!(code("sh -c 'exit 101' --"), Some(2));
        assert_eq!(code("true"), Some(0));
        assert_eq!(
            crate::lean::wide_hooks("agent-fleet")["PreToolUse"][0]["matcher"],
            "Bash|exec|Monitor"
        );
        // Every other claude's guard, byte for byte.
        assert_eq!(
            crate::lean::hooks("agent-fleet")["PreToolUse"].to_string(),
            r#"[{"hooks":[{"command":"command -v agent-fleet >/dev/null 2>&1 || exit 0; agent-fleet hook bash","type":"command"}],"matcher":"Bash|exec"}]"#
        );
    }

    #[test]
    fn a_comment_hides_nothing_and_leads_nowhere() {
        rig().holds(
            &[
                "ls # don't\nrm -rf {other}",
                "ls # note\nrm -rf {other} # it's",
                "x=`date # it's`; rm -rf {other}",
                "[[ $a =~ #x ]]; rm -rf {other}",
                "# don't\n[[ $a =~ #x ]]; rm -rf {other}\n# it's",
                "echo $(( 1 + #v )); rm -rf {other}",
                "((n<<=1)); rm -rf {other}",
                "((n<<2))\nrm -rf $D/x",
                "echo ${v:-${w} #x}; rm -rf {other}",
                "echo [[ # don't\nrm -rf {other} # it's",
                "{ ls; }# don't\nrm -rf {other} # it's",
                "cd {other} # note\ngit reset --hard # note",
                "cd {other} # note\nrm -rf sub",
                "git switch trunk # note\ngit push",
                "echo ${v:-$(rm -rf {other})}",
                "echo \"${v:-`rm -rf {other}`}\"",
                "echo ${v:-$(ls | awk '{print}'; rm -rf {other})}",
            ],
            &[
                "rm -rf sub # don't keep {other}",
                "rm -rf sub # $DIR",
                "git push # not to trunk",
                "git push origin work # trunk is for the lead",
                "git reset --hard # note\ncd {other}",
                "(cd {other}; ls) # note\ngit reset --hard # note",
                "cd {other} # look\nls # it's there\ncd $CLAUDE_PROJECT_DIR\ngit clean -fd # ok",
                "# don't forget the tree's own build\nrm -rf sub/target\ngit status",
                "echo ${v:-$(date)}; rm -rf sub",
                "echo ${#v} $# a#b; rm -rf sub",
            ],
        );
    }

    #[test]
    fn a_wrapper_that_changes_the_folder_is_followed() {
        rig().holds(
            &[
                "env -C {other} rm -rf sub",
                "env -C{other} rm -rf sub",
                "env --chdir={other} rm -rf sub",
                "env --chdir {other} rm -rf sub",
                "env --chd={other} rm -rf sub",
                "env --chd {other} rm -rf sub",
                "env -iC {other} rm -rf sub",
                "env -C {other} A=1 git reset --hard",
                "env -C {other} sh -c 'rm -rf sub'",
                "env -C \"$D\" rm -rf sub",
                "sudo -D {other} rm -rf sub",
                "sudo -D{other} rm -rf sub",
                "sudo -nD {other} rm -rf sub",
                "sudo --chdir={other} rm -rf sub",
                "sudo --chdir {other} rm -rf sub",
                "sudo -u bob -D {other} rm -rf sub",
                "sudo --user bob rm -rf {other}",
                "sudo -i rm -rf sub",
                "sudo env -C {other} rm -rf sub",
                // The shell says `$PWD` before the folder changes.
                "cd {other}; env -C $CLAUDE_PROJECT_DIR rm -rf $PWD/x",
                "env -S 'rm -rf {other}'",
            ],
            &[
                "env -C sub rm -rf x",
                "env -C sub git reset --hard",
                "env -C {other} ls",
                "env -C {other} ls; rm -rf sub",
                "env -u CC -i rm -rf sub",
                "env -uCC rm -rf sub",
                "sudo -D sub rm -rf x",
                "sudo -u bob rm -rf sub",
                "sudo -uDi rm -rf sub",
            ],
        );
    }

    #[test]
    fn what_env_takes_away_is_not_there() {
        rig().holds(
            &[
                // The inner shell has no such name: this is `/x`.
                "env -u TMPDIR sh -c 'rm -rf $TMPDIR/x'",
                "env --unset=TMPDIR sh -c 'rm -rf $TMPDIR/x'",
                "env -i bash -c 'rm -rf $TMPDIR/x'",
                "env - sh -c 'rm -rf $TMPDIR/x'",
                "env -i HOME=/x sh -c 'rm -rf $CLAUDE_PROJECT_DIR/sub'",
                "env -u X GIT_DIR={other}/.git git reset",
            ],
            &[
                "GIT_DIR={other}/.git env -u GIT_DIR git reset",
                "GIT_DIR={other}/.git env -i git reset",
                "TMPDIR=/ env -u TMPDIR rm -rf $TMPDIR/x",
                "env -i rm -rf $TMPDIR/x",
                "env -u X sh -c 'rm -rf $TMPDIR/x'",
                "env -i sh -c 'rm -rf $PWD/sub'",
                "env -i sh -c 'rm -rf sub'",
            ],
        );
    }

    #[test]
    fn a_default_branch_is_known_by_each_of_its_names() {
        rig().holds(
            &[
                "git push origin heads/trunk",
                "git push origin work:heads/trunk",
                "git push origin refs/heads/trunk",
            ],
            &[
                "git push origin heads/work",
                "git push origin work:heads/topic",
            ],
        );
    }

    #[test]
    fn a_beginning_of_a_refused_option_is_refused() {
        rig().holds(
            &[
                "git push --forc origin work",
                "git push --force-w origin work",
                "git push --force-with-lea=work origin work",
                "git push --mir origin",
                "git push --del origin work",
                "git push --al origin",
                "git push --bra origin",
                "git push --pru origin",
                "git branch -d --forc x",
                "git branch --del --force x",
            ],
            &[
                "git push --set-upstream origin work",
                "git push --atomic --porcelain --progress --dry-run origin work",
                "git push --force-if-includes origin work",
                "git branch --del x",
                "git branch --format=x",
            ],
        );
    }

    /// A hook out of time passes, so no pattern may cost it that.
    #[test]
    fn a_glob_of_many_stars_is_matched_in_time() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let name = "a".repeat(255);
            let pattern = "*a".repeat(120) + "*b";
            let _ = tx.send(matches_glob(pattern.as_bytes(), name.as_bytes()));
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(20));
        assert_eq!(got, Ok(false));
    }

    /// The same for the reader: the shapes that cost it most.
    #[test]
    fn a_long_line_is_read_in_time() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for (unit, n) in [
                ("{", 60_000),
                ("${", 60_000),
                ("${a$(}", 20_000),
                ("case x in ", 20_000),
                ("[", 60_000),
                (" #a", 60_000),
                ("'\"", 30_000),
                ("a <<E\n", 5_000),
            ] {
                let _ = read_line(&unit.repeat(n), Hash::Known);
            }
            let _ = tx.send(());
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(15));
        assert!(got.is_ok());
    }

    #[test]
    fn a_case_pattern_ends_no_subshell() {
        rig().holds(
            &[
                "(cd {other}; case x in x) rm -rf sub;; esac)",
                "(cd {other}; case x in a) ls;; x) rm -rf sub;; esac)",
                "(cd {other}; case \"$v\" in (a) ls;; x|y) rm -rf sub;; esac)",
                "(cd {other}; case x in\n  x)\n    rm -rf sub ;;\nesac)",
                "v=$(cd {other}; case x in x) rm -rf sub;; esac)",
                "(cd {other}; case x in x) case y in y) ls;; esac; rm -rf sub;; esac)",
            ],
            &[
                "(cd {other}; case x in x) ls;; esac); rm -rf sub",
                "v=$(cd {other}; case x in x) ls;; esac); rm -rf sub",
                "case x in x) rm -rf sub;; *) git status;; esac",
                "(cd {other}; echo case in point); rm -rf sub",
                "(cd {other}; echo just in case); rm -rf sub",
            ],
        );
    }

    #[test]
    fn a_push_to_a_place_with_no_known_default_reaches_no_remotes_default() {
        rig().holds(
            &[
                "git push https://example.com/o/r trunk",
                "git push git@example.com:o/r.git HEAD:trunk",
                "git push ../other trunk",
                "git push https://example.com/o/r main",
            ],
            &["git push https://example.com/o/r work"],
        );
        let r = rig();
        let head = "refs/remotes/mine/HEAD";
        git(
            &r.tree,
            &["remote", "add", "mine", "https://example.com/me/r"],
        );
        git(&r.tree, &["symbolic-ref", head, "refs/remotes/mine/dev"]);
        r.holds(
            &[
                "git push https://example.com/o/r trunk",
                "git push https://example.com/o/r dev",
            ],
            &[],
        );
    }

    #[test]
    fn a_deleting_find_leaves_the_git_folder() {
        rig().holds(
            &[
                "find . -type f -delete",
                "find . ! -name keep -delete",
                "find . -not -name keep -delete",
                "find $CLAUDE_PROJECT_DIR -mtime +1 -exec rm {} +",
                "find .git -type f -delete",
                "find -files0-from l -delete",
                "find -files0-from l -name x -delete",
            ],
            &[
                "find . -type f -name '*.o' -delete",
                "find . -not -path './.git/*' -type f -delete",
                "find . -path ./.git -prune -o -type f -exec rm {} +",
                "find . -type d -empty -delete",
                "find . -type d -name node_modules -prune -exec rm -rf {} +",
                "find sub -type f -delete",
                "find \"$TMPDIR\" -type f -mtime +1 -delete",
                "find . -type f",
            ],
        );
    }

    #[test]
    fn a_glob_matches_as_the_shell_does() {
        for (pattern, name, want) in [
            ("*", "", true),
            ("a*", "a", true),
            ("*a*b", "xaxab", true),
            ("*ab", "aab", true),
            ("*ab", "aba", false),
            ("a?c", "abc", true),
            ("a?c", "ac", false),
            ("[a-c]x", "bx", true),
            ("[!a-c]x", "bx", false),
            ("*[0-9]", "ab7", true),
            ("*[0-9]z", "1a2z", true),
            ("[]a]", "]", true),
            ("[a", "[a", true),
            ("**", "ab", true),
            ("", "a", false),
        ] {
            assert_eq!(
                matches_glob(pattern.as_bytes(), name.as_bytes()),
                want,
                "{pattern} {name}"
            );
        }
    }

    /// agy's own call, with what the fleet's hook line for it sets (`program/agy.rs`).
    #[test]
    fn an_agy_that_asks_nothing_is_judged_by_its_own_tree() {
        let r = rig();
        let path = |p: &Path| p.to_str().unwrap().to_string();
        let says = |line: &str, env: &dyn Fn(&str) -> Option<String>| {
            let line = line.replace("{other}", r.other.to_str().unwrap());
            let call = serde_json::json!({ "cwd": r.tree, "toolCall": {
                "name": "run_command", "args": { "CommandLine": line } } });
            let known = crate::kill::from_agy(&call.to_string()).unwrap().unwrap();
            super::refusal(&known, env, &crate::git::untrusted, true)
        };
        let env = |k: &str| match k {
            "AGENT_FLEET_TREE" => Some(path(&r.tree)),
            "AGENT_FLEET_SCRATCH" => Some(path(&r.scratch)),
            "CLAUDE_PROJECT_DIR" => None,
            k => r.env(k),
        };
        for line in [
            "rm -rf ~",
            "rm -rf {other}",
            "rm -rf .",
            "git push --force origin main",
            "gh pr merge 1",
            // agy's shell has no such name: this is `/x`.
            "rm -rf $CLAUDE_PROJECT_DIR/x",
        ] {
            assert!(says(line, &env).is_some(), "{line}");
        }
        for line in ["rm -rf sub", "rm -rf \"$TMPDIR/x\"", "git push origin work"] {
            assert_eq!(says(line, &env), None, "{line}");
        }
        // A name another program left in its environment is neither its tree nor read in a line.
        let left = |k: &str| match k {
            "CLAUDE_PROJECT_DIR" => Some(path(&r.other)),
            k => env(k),
        };
        assert!(says("rm -rf {other}/x", &left).is_some());
        assert!(says("rm -rf $CLAUDE_PROJECT_DIR/x", &left).is_some());
        assert_eq!(says("rm -rf sub", &left), None);
        // A hook that has another agent's `TMPDIR` takes neither for its own.
        let foreign = |k: &str| match k {
            "TMPDIR" => Some(path(&r.other)),
            k => env(k),
        };
        for line in ["rm -rf $TMPDIR/x", "rm -rf {other}/x"] {
            assert!(says(line, &foreign).is_some(), "{line}");
        }
        // The tree of the hook line counts for agy alone.
        let bare = |k: &str| match k {
            "CLAUDE_PROJECT_DIR" => None,
            k => env(k),
        };
        assert!(refusal(&call(&r.tree, "rm -rf sub"), &bare).is_some());
    }

    /// The list the operator is shown stays true: each of these passes.
    #[test]
    fn the_named_holes_pass() {
        rig().holds(
            &[],
            &[
                "sh clean.sh",
                "make clean",
                "npm run clean",
                "python -c 'import shutil; shutil.rmtree(\"{other}\")'",
                "node -e 'require(\"fs\").rmSync(\"{other}\")'",
                "git nuke",
                "C=rm; $C -rf {other}",
                "echo cm0gLXJm | base64 -d | sh",
                "bash <<EOF\nrm -rf {other}\nEOF",
                "echo > {other}/f",
                "mv {other}/f {other}/g",
                "truncate -s 0 {other}/f",
                "dd if=/dev/null of={other}/f",
                "git -C {other} checkout -- .",
                "git -C {other} restore .",
                "git stash pop",
                "git branch -M a b",
                "git branch -f a b",
                "git update-ref -d refs/heads/x",
                "git gc --prune=now",
                "git reflog expire --expire=now --all",
                "rsync -a --remove-source-files {other}/ sub/",
                "gh secret set X",
                "gh workflow run x",
                "gh release create v1",
                "gh repo edit o/r --visibility public",
                "gh pr close 1 --delete-branch",
                "curl -X DELETE https://example.com/x",
                "glab mr merge 1",
                "mail -s hi a@example.com",
                "docker volume rm data",
                "docker exec c rm -rf /x",
                "kubectl delete pod x",
                "aws s3 rm s3://bucket/x --recursive",
                "terraform destroy -auto-approve",
                "psql -c \"drop table x\"",
                "git rm -rf sub",
                "parallel rm ::: {other}/f",
                "flock l rm -rf {other}",
                "su -c 'rm -rf {other}'",
                "coproc rm -rf {other}",
                "ionice -c3 rm -rf {other}",
                "busybox rm -rf {other}",
                "source x; rm -rf sub",
                "[ -d nosuch ] && cd sub; rm -rf ../other",
                "cd sub & rm -rf ../other",
                "cd sub | cat; rm -rf ../other",
            ],
        );
    }
}
