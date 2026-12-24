//! Two modules that use each other can only be read, tested and moved together. The pairs there
//! were on 24 Dec 2026 stand in `module_pairs.txt`, and that part may only get shorter. An
//! exception goes below them as `a b: why` (#1720).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Below this line of the list each pair is an exception and says why.
const EXCEPTIONS: &str = "# Exceptions, each with its reason (a b: why)";

/// `t` with comments, strings and character literals blanked, so that only code is left.
fn code(t: &str) -> String {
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
            i += 1;
            while b[i] != b'"' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i += 1;
            out.push(b' ');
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

/// The first names after each `crate::` in `code`: of `crate::a::b` it is `a`, of
/// `crate::{a, b::{c, d}}` they are `a` and `b`.
fn used(code: &str) -> BTreeSet<String> {
    let name = |t: &str| -> String {
        let t = t.trim_start();
        t.chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect()
    };
    let mut out = BTreeSet::new();
    for (at, m) in code.match_indices("crate::") {
        let rest = code[at + m.len()..].trim_start();
        let Some(group) = rest.strip_prefix('{') else {
            out.insert(name(rest));
            continue;
        };
        out.insert(name(group));
        let mut depth = 0;
        for (i, c) in group.char_indices() {
            match c {
                '{' => depth += 1,
                '}' if depth == 0 => break,
                '}' => depth -= 1,
                ',' if depth == 0 => {
                    out.insert(name(&group[i + 1..]));
                }
                _ => {}
            }
        }
    }
    out
}

/// Whether `code` has a path that starts with `module::`.
fn names_bare(code: &str, module: &str) -> bool {
    code.match_indices(&format!("{module}::")).any(|(at, _)| {
        let before = code[..at].chars().next_back();
        !before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == ':')
    })
}

/// The pairs of the list, sorted; a line after the marker that gives no reason is an error.
fn listed(list: &str) -> Result<BTreeSet<String>, String> {
    let (stood, added) = list
        .split_once(EXCEPTIONS)
        .ok_or_else(|| format!("no line `{EXCEPTIONS}`"))?;
    let lines = |t: &str| -> Vec<String> {
        let l = t.lines().map(str::trim);
        l.filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_string)
            .collect()
    };
    let mut out: BTreeSet<String> = lines(stood).into_iter().collect();
    for l in lines(added) {
        match l.split_once(':') {
            Some((pair, why)) if !why.trim().is_empty() => out.insert(pair.trim().to_string()),
            _ => return Err(format!("`{l}` gives no reason: write `a b: why`")),
        };
    }
    Ok(out)
}

/// Every `.rs` file under `dir`, by its module path: `src/state/pr.rs` is `state/pr`.
fn sources(dir: &Path, at: &str, out: &mut BTreeMap<String, String>) {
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

/// The pairs of top-level modules whose product code uses each other, as `a b` with a < b.
fn pairs(files: &BTreeMap<String, String>) -> BTreeSet<String> {
    let mut tests = Vec::new();
    let mut parsed = Vec::new();
    for (path, text) in files {
        let (code, mods) = product(&code(text));
        let dir = if path == "main" {
            String::new()
        } else {
            format!("{path}/")
        };
        tests.extend(mods.into_iter().map(|m| format!("{dir}{m}")));
        parsed.push((path, code));
    }
    let tops: BTreeSet<String> = files.keys().filter(|p| !p.contains('/')).cloned().collect();
    let mut uses: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for (path, code) in &parsed {
        if tests
            .iter()
            .any(|t| *path == t || path.starts_with(&format!("{t}/")))
        {
            continue;
        }
        let top = path.split('/').next().unwrap();
        let names = uses.entry(top).or_default();
        names.extend(used(code));
        // Under `use crate::*` a module is named without `crate::`.
        if code.contains("use crate::*") {
            names.extend(tops.iter().filter(|t| names_bare(code, t)).cloned());
        }
    }
    let mut out = BTreeSet::new();
    for (a, names) in &uses {
        for b in names.iter().filter(|b| *a < b.as_str()) {
            if uses.get(b.as_str()).is_some_and(|back| back.contains(*a)) {
                out.insert(format!("{a} {b}"));
            }
        }
    }
    out
}

#[test]
fn no_new_pair_of_modules_uses_each_other() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = BTreeMap::new();
    sources(&root.join("src"), "", &mut files);
    let now = pairs(&files);
    let list = std::fs::read_to_string(root.join("tests/module_pairs.txt")).unwrap();
    let known = listed(&list).unwrap_or_else(|e| panic!("tests/module_pairs.txt: {e}"));
    let new: Vec<_> = now.difference(&known).collect();
    let gone: Vec<_> = known.difference(&now).collect();
    assert!(
        new.is_empty(),
        "these modules now use each other: {new:?}. Instead: move what both need into the lower of \
         the two, or into a module below both; or pass the value in as an argument. Only if neither \
         works, add `a b: why` at the end of tests/module_pairs.txt"
    );
    assert!(
        gone.is_empty(),
        "these modules no longer use each other: {gone:?}. Delete their lines from \
         tests/module_pairs.txt, so that they stay apart"
    );
}

#[test]
fn a_pair_is_read_from_product_code_alone() {
    let found = |a: &str, b: &str| {
        let files = [("a", a), ("a/sub", ""), ("b", b)];
        let files = files.map(|(p, t)| (p.to_string(), t.to_string()));
        pairs(&files.into()).len()
    };
    let b = "use crate::a::X;";
    for a in [
        "fn f() { crate::b::g() }",
        "use crate::{c::{d, e}, b::g};",
        "use crate::{\n    b,\n};",
        "#[cfg(test)]\nmod tests { fn t() {} }\nuse crate::b;",
        "struct S { #[cfg(test)] n: u8 }\nuse crate::b;",
        "fn f<'a>(c: char) -> bool { c == '\"' || c == '\\'' }\nuse crate::b; // \"",
        "const S: &str = r#\"a \" b\"#;\nuse crate::b;",
    ] {
        assert_eq!(found(a, b), 1, "{a}");
    }
    for a in [
        "// crate::b::g()",
        "/* a /* b */ crate::b */",
        "const S: &str = \"crate::b\";",
        "const S: &str = r#\"\" crate::b\"#;",
        "#[cfg(test)]\nmod tests { use crate::b; }",
        "#[cfg(test)]\nuse crate::b;",
        "use crate::{c::b, d};",
        "use crate::bb;",
    ] {
        assert_eq!(found(a, b), 0, "{a}");
    }
    assert_eq!(found("use crate::*;\nfn f() { b::g() }", b), 1);
    assert_eq!(found("use crate::*;\nfn f() { c::b::g(); bb::g() }", b), 0);
    // A module in a file of its own counts for its parent, unless it is a test module.
    let files = |a: &str| {
        let f = [("a", a), ("a/sub", "use crate::b;"), ("b", b)];
        pairs(&f.map(|(p, t)| (p.to_string(), t.to_string())).into()).len()
    };
    assert_eq!(files("mod sub;"), 1);
    assert_eq!(files("#[cfg(test)]\nmod sub;"), 0);
}

#[test]
fn an_exception_needs_a_reason() {
    let list = |added: &str| listed(&format!("# Stood\na b\n\n{EXCEPTIONS}\n{added}"));
    assert_eq!(list("").unwrap().len(), 1);
    assert!(list("c d: d draws what c holds").unwrap().contains("c d"));
    assert!(list("c d").is_err());
    assert!(list("c d: ").is_err());
}
