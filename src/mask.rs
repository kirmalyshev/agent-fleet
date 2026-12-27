//! Passwords and tokens are taken out of a text before it is kept (#2509): what a person typed in
//! a pane and what the agent answered. Run it before the text touches a disk, a spool or a log.
//!
//! It knows forms, not secrets: a password of plain words with no `=` or `:` before it is not
//! recognised. It runs on text of any shape, so every rule stays linear in its length. Every
//! mask is the same [`MASK`], so a masked text never says how long the secret was. In doubt it
//! masks: a masked word that was no secret costs less than a kept one.

use std::ops::Range;

/// The most of one record that is kept, in bytes: what a person typed, and an agent's answer.
pub const PROMPT_KEPT: usize = 8 * 1024;
pub const REPLY_KEPT: usize = 4 * 1024;

/// What of `text` is kept, `most` bytes of it: cut to twice that, masked, then cut. A secret the
/// first cut split stands past what the second keeps.
pub fn kept(text: &str, most: usize) -> String {
    let first = &text[..text.floor_char_boundary(2 * most)];
    let mut out = mask(first);
    if out.len() > most {
        out.truncate(out.floor_char_boundary(most));
        out.push('…');
    }
    out
}

pub const MASK: &str = "[masked]";

/// `text` with everything that looks like a secret replaced by [`MASK`].
pub fn mask(text: &str) -> String {
    let mut found = Vec::new();
    key_blocks(text, &mut found);
    known_prefixes(text, &mut found);
    mixed_runs(text, &mut found);
    hex_keys(text, &mut found);
    commands(text, &mut found);
    bare_names(text, &mut found);
    url_credentials(text, &mut found);
    named_values(text, &mut found);
    bearers(text, &mut found);
    wrapped_ends(text, &mut found);
    found.sort_by_key(|r| (r.start, r.end));

    let mut out = String::with_capacity(text.len());
    let mut kept_to = 0;
    let mut masked_to = None;
    for r in found {
        if masked_to.is_some_and(|end| r.start <= end) {
            // Overlapping or touching the mask before: one mask for both.
            kept_to = kept_to.max(r.end);
        } else {
            out.push_str(&text[kept_to..r.start]);
            out.push_str(MASK);
            kept_to = r.end;
        }
        masked_to = Some(kept_to);
    }
    out.push_str(&text[kept_to..]);
    out
}

/// The longest runs of characters `of` takes.
fn runs(text: &str, of: impl Fn(char) -> bool) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut from = None;
    for (i, c) in text.char_indices() {
        match (of(c), from) {
            (true, None) => from = Some(i),
            (false, Some(start)) => {
                out.push(start..i);
                from = None;
            }
            _ => {}
        }
    }
    out.extend(from.map(|start| start..text.len()));
    out
}

/// A PEM or OpenSSH private key, from its first line to its last; to the end of the text when the
/// last is not there.
fn key_blocks(text: &str, found: &mut Vec<Range<usize>>) {
    let mut from = 0;
    while let Some(at) = text[from..].find("-----BEGIN ").map(|i| from + i) {
        let line = text[at..].find('\n').map_or(text.len(), |i| at + i);
        if !text[at..line].contains("PRIVATE KEY") {
            from = at + 1;
            continue;
        }
        let end = text[at..]
            .find("-----END ")
            .map(|i| at + i)
            .and_then(|end| {
                let after = end + "-----END ".len();
                text[after..].find("-----").map(|i| after + i + 5)
            })
            .unwrap_or(text.len());
        found.push(at..end);
        from = end;
    }
}

/// What a provider's key or token starts with.
const PREFIXES: &[&str] = &[
    "sk-",
    "sk_live_",
    "sk_test_",
    "rk_live_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "xoxa-",
    "xoxb-",
    "xoxp-",
    "xoxr-",
    "xoxs-",
    "xapp-",
    "AKIA",
    "ASIA",
    "AIza",
    "npm_",
    "hf_",
];

/// The least that follows a prefix in a token.
const AFTER_PREFIX: usize = 8;

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "_-".contains(c)
}

/// Tokens with a known prefix, and JWTs.
fn known_prefixes(text: &str, found: &mut Vec<Range<usize>>) {
    for run in runs(text, |c| token_char(c) || c == '.') {
        let word = &text[run.clone()];
        let starts = |at: usize| !word[..at].ends_with(|c: char| c.is_ascii_alphanumeric());
        let token = PREFIXES.iter().find_map(|p| {
            word.match_indices(p)
                .find(|(at, _)| starts(*at) && word.len() - at >= p.len() + AFTER_PREFIX)
                .map(|(at, _)| at)
        });
        let jwt = word
            .match_indices("eyJ")
            .find(|(at, _)| starts(*at))
            .filter(|(at, _)| word[*at..].matches('.').count() >= 2)
            .map(|(at, _)| at);
        if let Some(at) = token.into_iter().chain(jwt).min() {
            found.push(run.start + at..run.start + word.trim_end_matches('.').len());
        }
    }
}

/// The shortest run that is a secret by its looks alone.
const LONG: usize = 20;

/// Long runs that mix lower case, upper case and digits: random keys, base64. A commit id or a
/// ULID has one case only.
fn mixed_runs(text: &str, found: &mut Vec<Range<usize>>) {
    for run in runs(text, |c| token_char(c) || "+/=".contains(c)) {
        let word = &text[run.clone()];
        if word.len() >= LONG
            && word.contains(|c: char| c.is_ascii_lowercase())
            && word.contains(|c: char| c.is_ascii_uppercase())
            && word.contains(|c: char| c.is_ascii_digit())
        {
            found.push(run);
        }
    }
}

/// Runs of 32 or 64 hex digits: the keys of many services look so, and the hub's own token. A
/// commit id has 40.
fn hex_keys(text: &str, found: &mut Vec<Range<usize>>) {
    for run in runs(text, |c| c.is_ascii_alphanumeric()) {
        let word = &text[run.clone()];
        if [32, 64].contains(&word.len()) && word.chars().all(|c| c.is_ascii_hexdigit()) {
            found.push(run);
        }
    }
}

/// The words of `line`, each with where it starts in the text, `from` being where the line does.
fn words_at(line: &str, from: usize) -> Vec<(usize, &str)> {
    runs(line, |c| !c.is_whitespace())
        .into_iter()
        .map(|r| (from + r.start, &line[r]))
        .collect()
}

/// `word` without the quotes it opens with and what closes a sentence or a quote after it, and
/// where that starts.
fn bare(at: usize, word: &str) -> (usize, &str) {
    let inner = word.trim_start_matches(['"', '\'', '`', '(']);
    let at = at + word.len() - inner.len();
    (
        at,
        inner.trim_end_matches(['"', '\'', '`', ')', ']', '.', ',', ';', ':', '?']),
    )
}

fn push_bare(at: usize, word: &str, found: &mut Vec<Range<usize>>) {
    let (at, word) = bare(at, word);
    if !word.is_empty() && !word.starts_with("[masked") {
        found.push(at..at + word.len());
    }
}

/// Passwords in command lines: `-u name:word`, `sshpass -p word`, `docker login -p word`,
/// `mysql -pword` and `IDENTIFIED BY 'word'`.
fn commands(text: &str, found: &mut Vec<Range<usize>>) {
    let mut from = 0;
    for line in text.split_inclusive('\n') {
        let words = words_at(line, from);
        from += line.len();
        let lower = line.to_ascii_lowercase();
        let takes_p = lower.contains("sshpass") || lower.contains("docker login");
        let mysql = lower.contains("mysql") || lower.contains("mariadb");
        for (i, &(at, word)) in words.iter().enumerate() {
            let next = words.get(i + 1).copied();
            if let Some((at, value)) = next.filter(|_| word == "-u" || word == "--user") {
                let (at, value) = bare(at, value);
                if let Some(colon) = value.find(':') {
                    push_bare(at + colon + 1, &value[colon + 1..], found);
                }
            }
            if let Some((at, value)) = next.filter(|_| takes_p && word == "-p") {
                push_bare(at, value, found);
            }
            if let Some(value) = word.strip_prefix("-p").filter(|_| takes_p || mysql) {
                push_bare(at + 2, value, found);
            }
            if word.eq_ignore_ascii_case("identified")
                && next.is_some_and(|(_, w)| w.eq_ignore_ascii_case("by"))
                && let Some(&(at, value)) = words.get(i + 2)
            {
                push_bare(at, value, found);
            }
        }
    }
}

/// The name at the end of `word`, lower case: `DB_PASSWORD` of `export…DB_PASSWORD`.
fn last_name(word: &str) -> String {
    let start = word.trim_end_matches(name_char).len();
    word[start..].to_lowercase()
}

/// `password hunter2`, `пароль это хантер2`: with no `=` or `:`, the next word goes when it
/// does not read as a plain word. `pass` and `key` are too common to count here.
fn bare_names(text: &str, found: &mut Vec<Range<usize>>) {
    let mut from = 0;
    for line in text.split_inclusive('\n') {
        let words = words_at(line, from);
        from += line.len();
        for (i, &(_, word)) in words.iter().enumerate() {
            let name = last_name(word);
            let named = [
                "password",
                "passwd",
                "passphrase",
                "token",
                "secret",
                "парол",
                "токен",
                "секрет",
            ]
            .iter()
            .any(|w| name.contains(w))
                || ["pwd", "pw", "pin", "пин"].contains(&name.as_str());
            if !named {
                continue;
            }
            let value = words[i + 1..]
                .iter()
                .take(3)
                .find(|(_, w)| !["is", "это", "-", "—", "–"].contains(w));
            if let Some(&(at, value)) = value {
                let (_, inner) = bare(at, value);
                let marked = inner
                    .chars()
                    .any(|c| c.is_numeric() || !(c.is_alphanumeric() || "-'’—–".contains(c)));
                if marked {
                    push_bare(at, value, found);
                }
            }
        }
    }
}

/// `scheme://user:password@host`: everything before the `@`.
fn url_credentials(text: &str, found: &mut Vec<Range<usize>>) {
    for (at, sep) in text.match_indices("://") {
        let from = at + sep.len();
        let authority = text[from..]
            .find(|c: char| c.is_whitespace() || "/?#\"'<>`".contains(c))
            .map_or(text.len(), |i| from + i);
        if let Some(i) = text[from..authority].rfind('@')
            && i > 0
        {
            found.push(from..from + i);
        }
    }
}

/// Whether a value given to `name` is a secret.
fn secret_name(name: &str) -> bool {
    let name = name.to_lowercase();
    [
        "password",
        "passwd",
        "passphrase",
        "secret",
        "token",
        "apikey",
        "authorization",
        "credential",
        "пароль",
        "токен",
        "секрет",
        "ключ",
    ]
    .iter()
    .any(|w| name.contains(w))
        || name.contains("mnemonic")
        || ["pwd", "pw", "pass", "pin", "пин", "key"].contains(&name.as_str())
        || ["_key", "-key", "_pass", "-pass"]
            .iter()
            .any(|end| name.ends_with(end))
}

fn name_char(c: char) -> bool {
    c.is_alphanumeric() || "_-".contains(c)
}

const QUOTES: [char; 3] = ['"', '\'', '`'];

/// The most that may stand between a name and its `=` or `:`, in words and in bytes.
const BETWEEN: usize = 4;
const LOOK_BACK: usize = 160;

/// `password: …`, `TOKEN=…`, `"api_key": "…"`, `the password of the server: …`, `--token …`:
/// the value.
fn named_values(text: &str, found: &mut Vec<Range<usize>>) {
    // Where the last value ends: an `=` inside it names nothing anew.
    let mut taken = 0;
    for (at, sep) in text.match_indices(['=', ':']) {
        // `://` is a URL's, not a value's.
        if at < taken || text[at..].starts_with("://") {
            continue;
        }
        let near = &text[text.floor_char_boundary(at.saturating_sub(LOOK_BACK))..at];
        let near = near
            .trim_end_matches(|c: char| c == ' ' || c == '\t' || c == '\\' || QUOTES.contains(&c));
        let line = near
            .rsplit(['\n', '!', '?', ';'])
            .next()
            .unwrap_or_default();
        let line = line.rsplit(". ").next().unwrap_or_default();
        let names: Vec<String> = line
            .split_whitespace()
            .rev()
            .take(BETWEEN + 1)
            .map(|w| last_name(w.trim_end_matches(|c: char| !name_char(c))))
            .filter(|n| secret_name(n))
            .collect();
        if names.is_empty() {
            continue;
        }
        let phrase = names
            .iter()
            .any(|n| n.contains("passphrase") || n.contains("mnemonic"));
        value(text, at + sep.len(), phrase, found);
        taken = found.last().map_or(taken, |r| r.end.max(taken));
    }
    for (at, _) in text.match_indices("--") {
        let flag = &text[at + 2..];
        let len = flag.find(|c| !name_char(c)).unwrap_or(flag.len());
        if secret_name(&flag[..len].to_lowercase()) && flag[len..].starts_with([' ', '\t']) {
            value(text, at + 2 + len, false, found);
        }
    }
}

/// Where the value that starts at or after `from`, on that line or the next, begins.
fn value_start(text: &str, from: usize) -> usize {
    let mut at = from;
    let mut lines = 0;
    // Spaces, one line end, and the marks a quoted file puts before a line.
    for c in text[from..].chars().take(64) {
        match c {
            '\n' if lines == 0 => lines += 1,
            ' ' | '\t' | '\r' | '=' | '>' | '|' | '\\' => {}
            _ => break,
        }
        at += c.len_utf8();
    }
    at
}

/// The value after `from`; with `phrase`, everything to the end of its line.
fn value(text: &str, from: usize, phrase: bool, found: &mut Vec<Range<usize>>) {
    let mut at = value_start(text, from);
    // A scheme's word before the value: `Authorization: Bearer …`.
    for word in ["bearer ", "basic ", "token "] {
        if text[at..]
            .get(..word.len())
            .is_some_and(|w| w.eq_ignore_ascii_case(word))
        {
            at = value_start(text, at + word.len());
            break;
        }
    }
    let rest = &text[at..];
    if phrase {
        let line = rest.split('\n').next().unwrap_or_default().trim_end();
        if !line.is_empty() && !line.starts_with(MASK) {
            found.push(at..at + line.len());
        }
        return;
    }
    if let Some(quote) = rest.chars().next().filter(|c| QUOTES.contains(c)) {
        let inside = at + quote.len_utf8();
        let mut escaped = false;
        let end = text[inside..]
            .find(|c: char| {
                let ends = c == '\n' || (c == quote && !escaped);
                escaped = c == '\\' && !escaped;
                ends
            })
            .map_or(text.len(), |i| inside + i);
        if end > inside {
            found.push(inside..end);
        }
        return;
    }
    // A password may hold any mark: only a space or a quote ends it, and what closes a
    // sentence or a bracket around it is left.
    let word = rest
        .find(|c: char| c.is_whitespace() || QUOTES.contains(&c))
        .map_or(rest, |i| &rest[..i])
        .trim_end_matches([',', ';', '.', ')', ']', '}', '>']);
    if !word.is_empty() && !MASK.starts_with(word) {
        found.push(at..at + word.len());
    }
}

/// `Bearer …` with no header's name before it.
fn bearers(text: &str, found: &mut Vec<Range<usize>>) {
    let lower = text.to_ascii_lowercase();
    for (at, word) in lower.match_indices("bearer ") {
        let from = at + word.len();
        let len = text[from..]
            .find(|c: char| !(token_char(c) || "+/=.~".contains(c)))
            .unwrap_or(text.len() - from);
        let token = &text[from..from + len];
        if len >= AFTER_PREFIX && token.contains(|c: char| c.is_ascii_digit()) {
            found.push(from..from + len);
        }
    }
}

/// The most lines one secret is followed over.
const WRAPPED: usize = 8;

/// A secret a line break cut in two: what stands first on the next line goes too, when it does
/// not read as a word.
fn wrapped_ends(text: &str, found: &mut Vec<Range<usize>>) {
    let mut more = Vec::new();
    for r in found.iter() {
        let mut end = r.end;
        for _ in 0..WRAPPED {
            let after = &text[end..];
            let after_break = after.strip_prefix('\\').unwrap_or(after);
            let after_break = after_break.strip_prefix('\r').unwrap_or(after_break);
            let Some(next) = after_break.strip_prefix('\n') else {
                break;
            };
            let next = next.trim_start_matches([' ', '\t', '>', '|']);
            let from = text.len() - next.len();
            let len = next
                .find(|c: char| !(token_char(c) || "+/=.".contains(c)))
                .unwrap_or(next.len());
            let piece = &next[..len];
            let digit = piece.contains(|c: char| c.is_ascii_digit());
            let cases = piece.contains(|c: char| c.is_ascii_lowercase())
                && piece.chars().skip(1).any(|c| c.is_ascii_uppercase());
            let assigns = piece.trim_end_matches('=').contains('=');
            if len < 4 || !(digit || cases) || assigns {
                break;
            }
            end = from + len;
            more.push(from..end);
        }
    }
    found.extend(more);
}

#[cfg(test)]
mod tests;
