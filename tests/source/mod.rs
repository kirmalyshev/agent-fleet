//! What the tests that read this crate's own source share.

use std::collections::BTreeMap;
use std::path::Path;

/// `t` with comments, strings and character literals blanked, so that only code is left, and the
/// plain strings that `keep` names.
fn code(t: &str, keep: impl Fn(&str) -> bool) -> String {
    let b = t.as_bytes();
    let word = |i: usize| b[i].is_ascii_alphanumeric() || b[i] == b'_';
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        let rest = &b[i..];
        if rest.starts_with(b"//") {
            i += rest.iter().position(|c| *c == b'\n').unwrap_or(rest.len());
        } else if rest.starts_with(b"/*") {
            let mut depth = 0;
            while i < b.len() {
                if b[i..].starts_with(b"/*") {
                    (depth, i) = (depth + 1, i + 2);
                } else if b[i..].starts_with(b"*/") {
                    (depth, i) = (depth - 1, i + 2);
                } else {
                    i += 1;
                }
                if depth == 0 {
                    break;
                }
            }
        } else if rest[0] == b'r' && (i == 0 || !word(i - 1) || b[i - 1] == b'b') && {
            let quote = rest[1..].iter().position(|c| *c != b'#');
            quote.is_some_and(|q| rest[1 + q] == b'"')
        } {
            let hashes = rest[1..].iter().position(|c| *c != b'#').unwrap();
            let end = format!("\"{}", "#".repeat(hashes));
            let body = i + hashes + 2;
            i = body + t[body..].find(&end).expect("a raw string ends") + end.len();
            out.push(b' ');
        } else if rest[0] == b'"' {
            let from = i;
            i += 1;
            while b[i] != b'"' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i += 1;
            if keep(&t[from + 1..i - 1]) {
                out.extend_from_slice(&b[from..i]);
            } else {
                out.push(b' ');
            }
        } else if rest[0] == b'\'' && rest.get(1) == Some(&b'\\') {
            i += 3;
            while b[i] != b'\'' {
                i += 1;
            }
            i += 1;
        } else if rest[0] == b'\'' && {
            // `'a'` is a character, `'a` a lifetime.
            let c = t[i + 1..].chars().next().map_or(1, char::len_utf8);
            rest.get(1 + c) == Some(&b'\'')
        } {
            i += 2 + t[i + 1..].chars().next().unwrap().len_utf8();
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

/// `code` without its `#[cfg(test)]` items, and the names of the test modules it keeps in files.
fn product(code: &str) -> (String, Vec<String>) {
    const TEST: &str = "#[cfg(test)]";
    let (mut out, mut files, mut rest) = (String::new(), Vec::new(), code);
    while let Some(at) = rest.find(TEST) {
        out += &rest[..at];
        let item = &rest[at + TEST.len()..];
        let (mut depth, mut end) = (0, item.len());
        for (i, c) in item.char_indices() {
            match c {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                _ => {}
            }
            // A field or an argument ends with what holds it, which is not the item's.
            if depth < 0 {
                end = i;
                break;
            }
            if depth == 0 && matches!(c, '}' | ';') {
                end = i + 1;
                break;
            }
        }
        if let Some((_, name)) = item[..end].split_once("mod ") {
            files.extend(name.strip_suffix(';').map(|n| n.trim().to_string()));
        }
        rest = &item[end..];
    }
    (out + rest, files)
}

/// Every `.rs` file under `dir`, by its module path: `src/state/pr.rs` is `state/pr`.
pub fn sources(dir: &Path, at: &str, out: &mut BTreeMap<String, String>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let path = e.unwrap().path();
        let stem = path.file_stem().unwrap().to_str().unwrap();
        if path.is_dir() {
            sources(&path, &format!("{at}{stem}/"), out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.insert(
                format!("{at}{stem}"),
                std::fs::read_to_string(&path).unwrap(),
            );
        }
    }
}

/// The product code of every module, test modules left out, with the plain strings that `keep`
/// names.
pub fn products(
    files: &BTreeMap<String, String>,
    keep: impl Fn(&str) -> bool,
) -> Vec<(&String, String)> {
    let mut tests = Vec::new();
    let mut parsed = Vec::new();
    for (path, text) in files {
        let (code, mods) = product(&code(text, &keep));
        let dir = if path == "main" {
            String::new()
        } else {
            format!("{path}/")
        };
        tests.extend(mods.into_iter().map(|m| format!("{dir}{m}")));
        parsed.push((path, code));
    }
    parsed.retain(|(path, _)| {
        !tests
            .iter()
            .any(|t| *path == t || path.starts_with(&format!("{t}/")))
    });
    parsed
}
