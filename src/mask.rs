//! Passwords and tokens are taken out of a text before it is kept (#2509): what a person typed in
//! a pane and what the agent answered. Run it before the text touches a disk, a spool or a log.
//!
//! It knows forms, not secrets: a short password typed bare, in words, is not recognised. Every
//! mask is the same [`MASK`], so a masked text never says how long the secret was. In doubt it
//! masks: a masked word that was no secret costs less than a kept one.

use std::ops::Range;

pub const MASK: &str = "[masked]";

/// `text` with everything that looks like a secret replaced by [`MASK`].
pub fn mask(text: &str) -> String {
    let mut found = Vec::new();
    key_blocks(text, &mut found);
    known_prefixes(text, &mut found);
    mixed_runs(text, &mut found);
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
            .find(|(at, _)| starts(*at) && word[*at..].matches('.').count() >= 2)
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
        || name == "pwd"
        || name == "key"
        || name.ends_with("_key")
        || name.ends_with("-key")
}

fn name_char(c: char) -> bool {
    c.is_alphanumeric() || "_-".contains(c)
}

const QUOTES: [char; 3] = ['"', '\'', '`'];

/// `password: …`, `TOKEN=…`, `"api_key": "…"`, `--token …`: the value.
fn named_values(text: &str, found: &mut Vec<Range<usize>>) {
    for (at, sep) in text.match_indices(['=', ':']) {
        let name = text[..at]
            .trim_end_matches(|c: char| c == ' ' || c == '\t' || c == '\\' || QUOTES.contains(&c));
        let start = name.trim_end_matches(name_char).len();
        // `://` is a URL's, not a value's.
        if secret_name(&name[start..]) && !text[at..].starts_with("://") {
            value(text, at + sep.len(), found);
        }
    }
    for (at, _) in text.match_indices("--") {
        let flag = &text[at + 2..];
        let len = flag.find(|c| !name_char(c)).unwrap_or(flag.len());
        if secret_name(&flag[..len]) && flag[len..].starts_with([' ', '\t']) {
            value(text, at + 2 + len, found);
        }
    }
}

/// The value that starts at or after `from`, on that line or the next.
fn value(text: &str, from: usize, found: &mut Vec<Range<usize>>) {
    let mut at = from;
    let mut lines = 0;
    // Spaces, one line end, and the marks a quoted file puts before a line.
    for c in text[from..].chars() {
        match c {
            '\n' if lines == 0 => lines += 1,
            ' ' | '\t' | '\r' | '=' | '>' | '|' | '\\' => {}
            _ => break,
        }
        at += c.len_utf8();
    }
    let rest = &text[at..];
    if let Some(quote) = rest.chars().next().filter(|c| QUOTES.contains(c)) {
        let inside = at + quote.len_utf8();
        let end = text[inside..]
            .find([quote, '\n'])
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
    let len = word.len();
    if ["bearer", "basic", "token"].contains(&word.to_lowercase().as_str()) {
        value(text, at + len, found);
    } else if len > 0 && !MASK.starts_with(word) {
        found.push(at..at + len);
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

/// A secret a line break cut in two: what stands first on the next line goes too, when it does
/// not read as a word.
fn wrapped_ends(text: &str, found: &mut Vec<Range<usize>>) {
    let mut more = Vec::new();
    for r in found.iter() {
        let mut end = r.end;
        loop {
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
            if len < 4 || !(digit || cases) {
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
