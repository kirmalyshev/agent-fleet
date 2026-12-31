//! The `paths` filters of a workflow file (#2254), read from its text without a YAML reader. What
//! it does not know gives no filter, so a red of that workflow holds every PR. And the limit of a step
//! ([`limit`]), by the same rule.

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

/// The `timeout-minutes` of a step, and whether the step is an action of the repository itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Limit {
    pub minutes: i64,
    pub is_action: bool,
}

/// The limit of the step GitHub shows as `step` in the job it shows as `job` (#3173), the same in
/// every leg of a matrix; `None` where the file does not say it plainly: another form, an
/// expression, a job of a called workflow, a step inside an action, or two steps of that name
/// with other limits.
pub(super) fn limit(text: &str, job: &str, step: &str) -> Option<Limit> {
    let lines = text.lines().map(uncommented);
    let lines: Vec<(usize, &str)> = lines
        .map(|l| (l.len() - l.trim_start().len(), l.trim()))
        .filter(|(_, said)| !said.is_empty())
        .collect();
    let start = lines.iter().position(|l| *l == (0, "jobs:"))? + 1;
    let jobs = block(&lines[start..], 0);
    let mut found = Vec::new();
    for (id, body) in entries(jobs) {
        let keys: Vec<_> = entries(body).collect();
        let value = |key: &str| {
            keys.iter()
                .find_map(|(k, _)| k.strip_prefix(key)?.strip_prefix(':'))
        };
        let name = match value("name") {
            Some(v) => plain_value(v.trim()),
            None => id.strip_suffix(':'),
        };
        // A leg is shown as `name (its values)`.
        let is_leg = |rest: &str| value("strategy").is_some() && rest.starts_with(" (");
        let rest = name.and_then(|n| job.strip_prefix(n));
        if !rest.is_some_and(|rest| rest.is_empty() || is_leg(rest)) {
            continue;
        }
        if value("steps") != Some("") {
            return None;
        }
        let margin = body.first()?.0;
        let steps = body.iter().position(|l| *l == (margin, "steps:"))? + 1;
        // The list may stand at the margin of its key.
        let is_of = |(at, said): &(usize, &str)| *at > margin || said.starts_with("- ");
        let end = body[steps..].iter().position(|l| !is_of(l));
        let end = end.map_or(body.len(), |e| steps + e);
        found.extend(limits(&body[steps..end], step)?);
    }
    let first = *found.first()?;
    found.iter().all(|l| *l == first).then_some(first)
}

/// The lines at the front of `lines` that are set in deeper than `than`.
fn block<'a, 'b>(lines: &'b [(usize, &'a str)], than: usize) -> &'b [(usize, &'a str)] {
    let end = lines.iter().position(|(at, _)| *at <= than);
    &lines[..end.unwrap_or(lines.len())]
}

/// Each line at the margin of `lines`, with what is set in under it.
fn entries<'a, 'b>(
    lines: &'b [(usize, &'a str)],
) -> impl Iterator<Item = (&'a str, &'b [(usize, &'a str)])> {
    let margin = lines.first().map_or(0, |(at, _)| *at);
    let at_margin = lines
        .iter()
        .enumerate()
        .filter(move |(_, (at, _))| *at == margin);
    at_margin.map(move |(i, (_, said))| (*said, block(&lines[i + 1..], margin)))
}

/// The limit of each step shown as `step`; `None` when one of them has none that is plain.
fn limits(steps: &[(usize, &str)], step: &str) -> Option<Vec<Limit>> {
    let margin = steps.first()?.0;
    let mut out = Vec::new();
    let starts = |(at, said): &(usize, &str)| *at == margin && said.starts_with("- ");
    let mut rest = steps;
    while let Some(first) = rest.first().filter(|l| starts(l)) {
        let end = rest[1..]
            .iter()
            .position(&starts)
            .map_or(rest.len(), |e| e + 1);
        let said = first.1[2..].trim_start();
        let keys_at = margin + first.1.len() - said.len();
        let keys: Vec<&str> = std::iter::once(said)
            .chain(
                rest[1..end]
                    .iter()
                    .filter(|(at, _)| *at == keys_at)
                    .map(|(_, s)| *s),
            )
            .collect();
        let value = |key: &str| {
            let v = keys
                .iter()
                .find_map(|k| k.strip_prefix(key)?.strip_prefix(": "))?;
            plain_value(v.trim())
        };
        let has = |key: &str| keys.iter().any(|k| k.starts_with(key));
        let shown = match has("name:") {
            true => value("name").map(String::from),
            false => value("uses")
                .or_else(|| value("run"))
                .map(|v| format!("Run {v}")),
        };
        if shown.as_deref() == Some(step) {
            let minutes = value("timeout-minutes")?.parse().ok().filter(|m| *m > 0)?;
            // One written in a way this reader does not know may be one.
            let is_other = |v: &str| v.contains('@') && !v.starts_with("./");
            let is_action = has("uses") && !value("uses").is_some_and(is_other);
            out.push(Limit { minutes, is_action });
        }
        rest = &rest[end..];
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
    fn a_steps_limit_is_read_only_where_the_file_says_it_plainly() {
        let file = r#"
name: ci
on: push
jobs:
  build:
    strategy:
      matrix:
        os: [a, b]
    steps:
      - name: Tests
        timeout-minutes: 9
  # set in deeper, and a name of its own
  mac:
    name: "Mac tests" # shown so
    timeout-minutes: 50
    steps:
      - uses: actions/checkout@v4
        timeout-minutes: 3
      - name: Tests
        env:
          timeout-minutes: 99
        run: |
          timeout-minutes: 98
          - name: Lint
        timeout-minutes: 35 # long
      - run: make lint
        timeout-minutes: 4
      - name: Asked
        timeout-minutes: ${{ inputs.minutes }}
      - name: None
        run: make
      - name: Twice
        timeout-minutes: 1
      - name: Twice
        timeout-minutes: 2
  called:
    uses: ./.github/workflows/other.yml
  flat:
    runs-on: x
    steps:
    - name: Lint
      timeout-minutes: 3
    - timeout-minutes: 6
      name: Late
    needs: mac
"#;
        for (job, step, limit) in [
            ("Mac tests", "Run actions/checkout@v4", Some(3)),
            ("Mac tests", "Tests", Some(35)),
            ("Mac tests", "Run make lint", Some(4)),
            ("Mac tests", "Asked", None),
            ("Mac tests", "None", None),
            ("Mac tests", "Twice", None),
            ("Mac tests", "Lint", None),
            ("Mac tests", "Post Run actions/checkout@v4", None),
            ("mac", "Tests", None),
            ("build", "Tests", Some(9)),
            ("build (a)", "Tests", Some(9)),
            ("Mac tests (a)", "Tests", None),
            ("called", "Tests", None),
            ("flat", "Lint", Some(3)),
            ("flat", "Late", Some(6)),
            ("absent", "Lint", None),
        ] {
            let got = super::limit(file, job, step);
            assert_eq!(got.map(|l| l.minutes), limit, "{job} / {step}");
        }
        let own = |uses: &str| {
            let file = format!(
                "jobs:\n  a:\n    steps:\n    - uses: {uses}\n      name: s\n      timeout-minutes: 1\n"
            );
            super::limit(&file, "a", "s").unwrap().is_action
        };
        assert!(own("./.github/actions/cache") && own("\"${{ x }}\"") && !own("actions/cache@v4"));
        assert_eq!(super::limit("on: push\n", "mac", "Tests"), None);
    }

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
