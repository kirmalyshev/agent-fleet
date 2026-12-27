//! The `paths` filters of a workflow file (#2254), read from its text without a YAML reader. What
//! it does not know gives no filter, so a red of that workflow holds every PR.

/// A workflow's `name`, and the patterns of its `push` and `pull_request` together: `None` when
/// either has no `paths`, or anything in them is not known.
pub(super) fn read(text: &str) -> (Option<&str>, Option<Vec<&str>>) {
    let name = text
        .lines()
        .find_map(|l| l.strip_prefix("name:"))
        .map(|v| unquoted(uncommented(v)));
    (name, paths(text))
}

/// A workflow's name where the file says it plainly: `Some(None)` where it plainly has none,
/// `None` where this reader cannot tell (#2628). Unlike [`read`], for who must not mistake one.
pub(super) fn plain_name(text: &str) -> Option<Option<&str>> {
    let mut lines = text
        .lines()
        .map(uncommented)
        .filter(|l| !l.trim().is_empty())
        .peekable();
    // A whole document set in from the margin would hide its keys from the check below.
    if lines.peek().is_some_and(|l| l.starts_with([' ', '\t'])) {
        return None;
    }
    let mut name = None;
    while let Some(line) = lines.next() {
        if line.starts_with([' ', '\t']) || line == "---" {
            continue;
        }
        // Every key at the margin is a bare word, or one of them could be `name` in disguise.
        let (key, value) = line.split_once(':')?;
        let bare = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
        if !key.chars().all(bare) || !(value.is_empty() || value.starts_with(' ')) {
            return None;
        }
        if key != "name" {
            continue;
        }
        // A second name, or one that goes on in the next line.
        if name.is_some() || lines.peek().is_some_and(|l| l.starts_with([' ', '\t'])) {
            return None;
        }
        name = Some(plain_value(value.trim())?);
    }
    Some(name)
}

/// What a workflow uses of its own repository `repo`, as paths from the root without any
/// `@ref`; `None` when a `uses` is written so that this reader cannot tell what it names.
pub(super) fn local_uses<'a>(text: &'a str, repo: &str) -> Option<Vec<&'a str>> {
    let mut out = Vec::new();
    for line in text.lines().map(uncommented) {
        let said = line.trim_start();
        let said = said.strip_prefix("- ").unwrap_or(said).trim_start();
        let Some(value) = said.strip_prefix("uses:") else {
            // The key in another form: quoted, spaced, or inside `{ }`.
            let disguised = line.match_indices("uses").any(|(at, word)| {
                let before = line[..at].chars().next_back();
                !before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-')
                    && line[at + word.len()..]
                        .trim_start_matches(['"', '\'', ' '])
                        .starts_with(':')
            });
            if disguised {
                return None;
            }
            continue;
        };
        let value = plain_value(value.trim())?;
        let own = value.strip_prefix("./").or_else(|| {
            let start = value.get(..repo.len())?;
            (start.eq_ignore_ascii_case(repo)).then(|| value[repo.len()..].strip_prefix('/'))?
        });
        out.extend(own.map(|p| p.split('@').next().unwrap_or(p)));
    }
    Some(out)
}

/// A one-line value that means what it shows: quoted with nothing to undo inside, or bare and
/// not the start of another form.
fn plain_value(v: &str) -> Option<&str> {
    for quote in ['\'', '"'] {
        if let Some(rest) = v.strip_prefix(quote) {
            let inner = rest.strip_suffix(quote)?;
            return (!inner.contains([quote, '\\'])).then_some(inner);
        }
    }
    let other = ['>', '|', '&', '*', '!', '{', '[', '%', '@', '`'];
    (!v.is_empty() && !v.starts_with(other) && !v.contains(": ")).then_some(v)
}

fn uncommented(line: &str) -> &str {
    if line.trim_start().starts_with('#') {
        return "";
    }
    line.split(" #").next().unwrap_or_default().trim_end()
}

fn unquoted(v: &str) -> &str {
    let v = v.trim();
    ['\'', '"']
        .iter()
        .find_map(|q| v.strip_prefix(*q)?.strip_suffix(*q))
        .unwrap_or(v)
}

fn paths(text: &str) -> Option<Vec<&str>> {
    let mut lines = text.lines().map(uncommented);
    lines.find(|l| *l == "on:")?;
    // 0 is `push`, 1 is `pull_request`.
    let mut of: [Option<Vec<&str>>; 2] = [None, None];
    let mut anchor = None;
    let (mut event, mut listing) = (None, false);
    for line in lines.filter(|l| !l.is_empty()) {
        let said = line.trim_start();
        let indent = line.len() - said.len();
        if indent == 0 {
            break;
        }
        if indent == 2 {
            listing = false;
            event = match said.split_once(':') {
                Some((key @ ("push" | "pull_request"), value)) => {
                    if !value.is_empty() {
                        return None;
                    }
                    Some(usize::from(key == "pull_request"))
                }
                _ => None,
            };
            continue;
        }
        let Some(at) = event else {
            continue;
        };
        if let Some(item) = said.strip_prefix("- ") {
            if listing {
                of[at].as_mut()?.push(unquoted(item));
            }
            continue;
        }
        let (key, value) = said.split_once(':')?;
        listing = false;
        match (key, value.trim()) {
            ("paths", "") => (of[at], listing) = (Some(Vec::new()), true),
            ("paths", v) if v.starts_with('&') => {
                anchor = Some((&v[1..], at));
                (of[at], listing) = (Some(Vec::new()), true);
            }
            ("paths", v) => {
                let (_, from) = anchor.filter(|(name, _)| v.strip_prefix('*') == Some(name))?;
                of[at] = of[from].clone();
            }
            ("branches" | "types" | "tags" | "branches-ignore" | "tags-ignore", _) => {}
            _ => return None,
        }
    }
    let [push, pulls] = of;
    let (push, pulls) = (push?, pulls?);
    if push.is_empty() || pulls.is_empty() {
        return None;
    }
    let all: Vec<&str> = push.into_iter().chain(pulls).collect();
    all.iter().all(|p| known(p)).then_some(all)
}

/// A literal path, or all under a literal folder. Every other pattern of GitHub's is not known.
fn known(pattern: &str) -> bool {
    let literal = |p: &str| !p.is_empty() && !p.contains(['*', '?', '[', ']', '+', '!', '{', '\\']);
    pattern == "**" || literal(pattern.strip_suffix("/**").unwrap_or(pattern))
}

/// Whether a `known` pattern names `file`.
pub(super) fn names(pattern: &str, file: &str) -> bool {
    match pattern.strip_suffix("**") {
        Some(folder) => file.starts_with(folder),
        None => pattern == file,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_name_is_read_only_where_the_file_says_it_plainly() {
        for (text, name) in [
            ("name: weekly\non:\n  push:\n", Some("weekly")),
            ("name: 'Phone app' # the app\n", Some("Phone app")),
            ("---\nname: \"web\"\n", Some("web")),
            ("on:\n  push:\njobs:\n  a:\n    name: weekly\n", None),
        ] {
            assert_eq!(super::plain_name(text), Some(name), "{text:?}");
        }
        for text in [
            "\"name\": weekly\n",
            "'name': weekly\n",
            "name : weekly\n",
            "name:weekly\n",
            "{name: weekly}\n",
            "? name\n: weekly\n",
            "  name: weekly\n",
            "name: \"week\\x6cy\"\n",
            "name: 'it''s'\n",
            "name: >\n  weekly\n",
            "name: weekly\n  report\n",
            "name:\n  weekly\n",
            "name: &n weekly\n",
            "name: *n\n",
            "name: \"a #1\"\n",
            "name: a\nname: b\n",
        ] {
            assert_eq!(super::plain_name(text), None, "{text:?}");
        }
    }
}
