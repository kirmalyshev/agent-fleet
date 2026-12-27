//! The steps a message leaves to the operator (#2565): a question, a `! <command>` to type, a
//! request to act, an item of a list of what waits for them. One paragraph or list item is one
//! step. Read from the words alone, in English and Russian; a miss is better than a false alarm,
//! so an imperative counts only where it is plainly one.

/// Stands for a code span or a quote in a line's own words.
const CUT: char = '§';

/// A paragraph or a list item, with the code blocks under it.
#[derive(Default)]
struct Block {
    raw: String,
    /// Its own words, a line each: no code, quotes or links.
    prose: Vec<String>,
    command: bool,
    item: bool,
}

/// The raw text of each step, empty when the message leaves the operator nothing to do.
pub(super) fn steps(message: &str) -> Vec<String> {
    let mut steps = Vec::new();
    // A heading such as "What waits for you:" whose list has not been seen yet.
    let mut heading: Option<(String, bool)> = None;
    for block in blocks(message) {
        let waits = block.prose.iter().any(|l| says_it_waits(l));
        if let Some((head, listed)) = heading.take() {
            if block.item {
                if !block.prose.iter().any(|l| is_nothing(l)) {
                    steps.push(block.raw);
                }
                heading = Some((head, true));
                continue;
            }
            if !listed {
                steps.push(head);
            }
        }
        // A command is typed only if what introduces it holds.
        let command = block.command && !block.prose.last().is_some_and(|l| ends_hanging(l));
        let asks = command || block.prose.iter().any(|l| question(l) || instructs(l));
        let is_heading = waits
            && block.prose.last().is_some_and(|l| {
                let l = l.trim_end_matches(['*', '_', ' ']);
                l.ends_with(':') || l.starts_with('#')
            });
        if is_heading && !asks {
            heading = Some((block.raw, false));
        } else if asks || waits {
            steps.push(block.raw);
        }
    }
    if let Some((head, false)) = heading {
        steps.push(head);
    }
    steps
}

fn blocks(message: &str) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut block = Block::default();
    let mut fenced = false;
    let end = |block: &mut Block, blocks: &mut Vec<Block>| {
        if !block.raw.is_empty() {
            blocks.push(std::mem::take(block));
        }
    };
    for line in message.lines() {
        let trimmed = line.trim_start();
        let fence = trimmed.starts_with("```") || trimmed.starts_with("~~~");
        if fence || fenced {
            // A code block belongs to the words above it, also across a blank line.
            if block.raw.is_empty() {
                block = blocks.pop().unwrap_or_default();
            }
            block.command |= fenced && !fence && is_command(trimmed);
            fenced ^= fence;
        } else if trimmed.is_empty() {
            end(&mut block, &mut blocks);
            continue;
        } else if !trimmed.starts_with('>') {
            let item = after_marker(trimmed);
            if item.is_some() || trimmed.starts_with('#') {
                end(&mut block, &mut blocks);
                block.item = item.is_some();
            }
            let text = item.unwrap_or(trimmed);
            let (words, command) = own_words(text);
            block.command |= command || is_command(text);
            let bare = words.chars().all(|c| !c.is_alphanumeric());
            // A command after "Paste this:" is that step and not a second one, also with a few
            // words of its own behind it.
            let introduced = || {
                let last = blocks.last().and_then(|b| b.prose.last());
                last.is_some_and(|l| l.trim_end_matches(['*', '_', ' ']).ends_with(':'))
            };
            let under = text.starts_with("`! ") && introduced();
            if block.command && (bare || under) && block.raw.is_empty() && !block.item {
                block = blocks.pop().unwrap_or_default();
                block.command = true;
            }
            if !bare {
                block.prose.push(words);
            }
        }
        block.raw.push_str(line);
        block.raw.push('\n');
    }
    end(&mut block, &mut blocks);
    blocks
}

fn after_marker(line: &str) -> Option<&str> {
    if let Some(rest) = ["- ", "* ", "+ "].iter().find_map(|m| line.strip_prefix(m)) {
        return Some(rest);
    }
    let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    (digits > 0)
        .then(|| &line[digits..])
        .and_then(|r| r.strip_prefix(". ").or_else(|| r.strip_prefix(") ")))
}

/// `! <command>`, what the operator types at a prompt; not the placeholder itself.
fn is_command(text: &str) -> bool {
    text.strip_prefix("! ")
        .and_then(|c| c.chars().next())
        .is_some_and(|c| c.is_ascii_alphanumeric() || "./~$".contains(c))
}

/// The line without code, quoted text and links, and whether one of its code spans is a command.
fn own_words(line: &str) -> (String, bool) {
    let (mut words, mut span, mut command) = (String::new(), String::new(), false);
    let mut until = None;
    for c in line.chars() {
        match until {
            Some(end) if c == end => {
                command |= end == '`' && is_command(&span);
                span.clear();
                until = None;
            }
            Some(_) => span.push(c),
            None => match c {
                '`' | '"' => until = Some(c),
                '«' => until = Some('»'),
                '“' => until = Some('”'),
                _ => {
                    words.push(c);
                    continue;
                }
            },
        }
        if until.is_some() && span.is_empty() {
            words.push(CUT);
        }
    }
    let words = words
        .split(' ')
        .map(|w| if w.contains("://") { "§" } else { w })
        .collect::<Vec<_>>()
        .join(" ");
    // A link that ends a question keeps its mark.
    let words = match line.ends_with('?') && !words.ends_with('?') && until.is_none() {
        true => words + "?",
        false => words,
    };
    (words, command)
}

/// A `?` that ends a word.
fn question(words: &str) -> bool {
    let mut chars = words.chars().peekable();
    while let Some(c) = chars.next() {
        if matches!(c, '?' | '？')
            && chars
                .peek()
                .is_none_or(|n| n.is_whitespace() || "*_)]".contains(*n))
        {
            return true;
        }
    }
    false
}

/// The line's sentences, lowercase, without emphasis, their words one space apart. A colon ends
/// none: "waits for you: nothing".
fn sentences(words: &str) -> impl Iterator<Item = String> {
    words
        .to_lowercase()
        .replace(['*', '_', '#'], "")
        .replace('’', "'")
        .split_inclusive(['.', ';', '!', '?', '…', '—', '('])
        .map(|s| {
            let s = s.trim_matches(|c: char| !(c.is_alphanumeric() || c == CUT));
            s.split_whitespace().collect::<Vec<_>>().join(" ")
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .into_iter()
}

/// Where `phrase` stands in `sentence` as whole words.
fn find(sentence: &str, phrase: &str) -> Option<usize> {
    sentence.match_indices(phrase).map(|(i, _)| i).find(|&i| {
        let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
        edge(sentence[..i].chars().next_back()) && edge(sentence[i + phrase.len()..].chars().next())
    })
}

/// Each sentence, and whether it hangs on an "if": such a step asks nothing yet. "Then …" after
/// one hangs with it.
fn conditioned(words: &str) -> impl Iterator<Item = (String, bool)> {
    let mut before = false;
    // Whole sentences: a dash or a bracket inside one does not end its "if".
    let whole = words.split_inclusive(['.', ';', '!', '?', '…']);
    whole.flat_map(move |sentence| {
        let parts: Vec<String> = plain(sentence).collect();
        let starts = |w: &[&str]| {
            parts
                .first()
                .is_some_and(|s| w.iter().any(|w| s.starts_with(w)))
        };
        // "If you have a minute" asks now, politely.
        let polite = starts(&[
            "if you can",
            "if you have",
            "если можете",
            "если будет минута",
        ]);
        before = !polite
            && (starts(&["if ", "and if ", "but if ", "если ", "а если ", "но если "])
                || before && starts(&["then ", "тогда "]));
        let hangs = before;
        parts.into_iter().map(move |s| (s, hangs))
    })
}

fn ends_hanging(words: &str) -> bool {
    conditioned(words).last().is_some_and(|(_, hangs)| hangs)
}

/// What titles a list of what waits for the operator. In running text these words mostly
/// describe something ("you see what waits for you"), so they count only as a title.
const WAITS: [&str; 9] = [
    "waits for you",
    "wait for you",
    "waiting for you",
    "waiting on you",
    "needs you",
    "ждет тебя",
    "ждут тебя",
    "ждет вас",
    "ждет от тебя",
];

/// What asks for something wherever it stands.
const NEEDS: [&str; 11] = [
    "need from you",
    "needs from you",
    "needed from you",
    "your move",
    "от тебя нужно",
    "от вас нужно",
    "нужно от тебя",
    "с тебя",
    "за тобой",
    "тебе нужно",
    "тебе надо",
];

const NO: [&str; 9] = [
    "nothing",
    "none",
    "no",
    "not",
    "never",
    "ничего",
    "не",
    "нет",
    "никакие",
];

fn plain(words: &str) -> impl Iterator<Item = String> {
    sentences(words).map(|s| s.replace('ё', "е"))
}

/// The line says something waits for the operator, and does not say that nothing does.
fn says_it_waits(words: &str) -> bool {
    let titles = words.starts_with('#') || words.trim_end_matches(['*', '_', ' ']).ends_with(':');
    plain(words).any(|s| {
        let titled = WAITS
            .iter()
            .filter(|w| titles || s.starts_with(*w) || s.starts_with(&format!("what {w}")));
        titled.chain(&NEEDS).any(|w| {
            let Some(at) = find(&s, w) else { return false };
            let after = s[at + w.len()..].trim_start_matches([':', ' ', ',', '-']);
            !NO.iter()
                .any(|no| find(&s[..at], no).is_some() || find(after, no).is_some_and(|i| i == 0))
        })
    })
}

fn is_nothing(words: &str) -> bool {
    plain(words).next().is_none_or(|s| {
        NO[..2]
            .iter()
            .chain(&["ничего"])
            .any(|no| find(&s, no).is_some_and(|i| i == 0))
    })
}

const VERBS: [&str; 7] = [
    "run", "paste", "sign in", "log in", "press", "open", "approve",
];

/// What follows a verb that opens a sentence as an order: "run the …", not "run time: …".
const OBJECTS: [&str; 8] = ["this", "these", "the", "it", "a", "both", "your", "§"];

const RUSSIAN: [&str; 14] = [
    "запусти",
    "запустите",
    "вставь",
    "вставьте",
    "выполни",
    "выполните",
    "войди",
    "войдите",
    "залогинься",
    "нажми",
    "открой",
    "откройте",
    "одобри",
    "подтверди",
];

/// The line asks the operator to act.
fn instructs(words: &str) -> bool {
    // A table's cell that says "Run the checks" names a change, it orders nothing.
    if words.starts_with('|') {
        return false;
    }
    conditioned(words)
        .filter(|(_, hangs)| !hangs)
        .any(|(s, _)| {
            let first = |verb: &str| {
                let rest = s.strip_prefix(verb)?;
                rest.strip_prefix(' ')
            };
            let ordered = VERBS.iter().any(|v| {
                let order = first(v).is_some_and(|rest| {
                    matches!(*v, "sign in" | "log in")
                        || OBJECTS.iter().any(|o| find(rest, o) == Some(0))
                });
                // "you need to …" opens the sentence; after a noun it describes ("the one command you
                // need to run").
                let told = ["you need to", "you have to", "you must", "you'll need to"]
                    .iter()
                    .any(|p| {
                        find(&s, &format!("{p} {v}"))
                            .is_some_and(|at| s[..at].split_whitespace().count() < 2)
                    });
                order
                    || told
                    || find(&s, &format!("please {v}")).is_some()
                    || find(&s, v).is_some()
                        && ["when you are at", "when you're at", "when you wake"]
                            .iter()
                            .any(|when| find(&s, when).is_some())
            });
            ordered
                || find(&s, "paste this").is_some()
                || RUSSIAN.iter().any(|w| find(&s, w).is_some())
        })
}
