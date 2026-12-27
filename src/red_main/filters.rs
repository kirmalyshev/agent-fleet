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
