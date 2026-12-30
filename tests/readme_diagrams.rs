//! The README is a short front page: its animated diagrams sit under their headings, and the
//! manual it links to keeps every section that moved out of it.

use std::path::Path;

/// (document, heading, gif file) — the section each diagram illustrates.
const DIAGRAMS: &[(&str, &str, &str)] = &[
    ("README.md", "## The problem", "bottleneck.gif"),
    ("README.md", "## How it works", "team.gif"),
    ("docs/GUIDE.md", "## How it works", "hub-and-hosts.gif"),
    ("docs/GUIDE.md", "## How it works", "claim.gif"),
    ("docs/GUIDE.md", "## How it works", "doorbell.gif"),
    ("docs/GUIDE.md", "## How a task is routed", "routing.gif"),
    ("docs/GUIDE.md", "## The life of a task", "task-life.gif"),
    (
        "docs/GUIDE.md",
        "## When an agent stops",
        "agent-states.gif",
    ),
    ("docs/GUIDE.md", "### Clean up worktrees", "cleanup.gif"),
];

/// The manual's sections that left the README for docs/GUIDE.md: each keeps its heading, and so
/// its anchor, there.
const MOVED: &[&str] = &[
    "## Prerequisites",
    "## Connect a repository",
    "### Clean up worktrees",
    "## Per-worktree dev environments",
    "## Run the hub and host as services",
    "## Wire the agents",
    "## Watch and steer the fleet: `agent-fleet tui`",
    "## Configuration",
    "## How a task is routed",
    "## The life of a task",
    "## When an agent stops",
    "## Roles",
    "## Glossary",
    "## Commands",
    "## Security",
];

/// The text under `heading`, up to the next heading of any level (code blocks skipped).
fn section(text: &str, heading: &str) -> String {
    let mut lines = text.lines().skip_while(|l| *l != heading);
    assert!(lines.next().is_some(), "no heading {heading:?}");
    let mut in_code = false;
    let mut out = String::new();
    for l in lines {
        in_code ^= l.starts_with("```");
        if !in_code && l.starts_with('#') {
            break;
        }
        out.push_str(l);
        out.push('\n');
    }
    out
}

/// The alt text of the image `path` in `body`: `![alt](path)`, or `<img alt="..." src="path">`
/// where the page sets the width.
fn alt<'a>(body: &'a str, path: &str) -> Option<&'a str> {
    if let Some(at) = body.find(&format!("]({path})")) {
        return body[..at].rsplit_once("![").map(|(_, alt)| alt);
    }
    let at = body.find(&format!("src=\"{path}\""))?;
    let (_, tag) = body[..at].rsplit_once("<img ")?;
    tag.split_once("alt=\"")?.1.split('"').next()
}

#[test]
fn each_diagram_is_a_small_gif_under_its_heading() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for (doc, heading, gif) in DIAGRAMS {
        let text = std::fs::read_to_string(root.join(doc)).unwrap();
        let body = section(&text, heading);
        let path = if doc.starts_with("docs/") {
            format!("images/{gif}")
        } else {
            format!("docs/images/{gif}")
        };
        let alt = alt(&body, &path)
            .unwrap_or_else(|| panic!("{gif} is not an image under {heading:?} in {doc}"));
        assert!(
            !alt.contains(']') && !alt.contains('\n'),
            "{gif} is not linked as an image"
        );
        assert!(alt.len() > 20, "{gif} needs English alt text, got {alt:?}");

        let bytes = std::fs::read(root.join("docs/images").join(gif))
            .unwrap_or_else(|e| panic!("{gif}: {e}"));
        assert!(bytes.starts_with(b"GIF89a"), "{gif} is not a GIF");
        assert!(
            bytes.len() <= 1 << 20,
            "{gif} is {} bytes, over 1 MiB",
            bytes.len()
        );
        let ext = bytes
            .windows(11)
            .position(|w| w == b"NETSCAPE2.0")
            .unwrap_or_else(|| panic!("{gif} has no loop extension"));
        assert_eq!(bytes[ext + 13..ext + 15], [0, 0], "{gif} must loop forever");
    }
}

#[test]
fn the_diagrams_can_be_rendered_again() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/images");
    let src = std::fs::read_to_string(dir.join("diagrams.html")).unwrap();
    let script = std::fs::read_to_string(dir.join("render-diagrams.py")).unwrap();
    for (_, _, gif) in DIAGRAMS {
        let id = gif.trim_end_matches(".gif");
        assert!(
            src.contains(&format!("id=\"{id}\" data-cycle=")),
            "diagrams.html has no figure {id}"
        );
    }
    assert!(src.contains("function seek("));
    assert!(script.contains("diagrams.html"));
}

#[test]
fn the_readme_is_a_short_front_page_and_the_guide_keeps_the_manual() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let readme = std::fs::read_to_string(root.join("README.md")).unwrap();
    let guide = std::fs::read_to_string(root.join("docs/GUIDE.md")).unwrap();
    let lines = readme.lines().count();
    assert!(lines <= 150, "README is {lines} lines, over 150");
    for heading in MOVED {
        assert!(
            guide.lines().any(|l| l == *heading),
            "docs/GUIDE.md has no {heading:?}"
        );
    }
    // #704: the task lifecycle tells a hand-spawned reviewer why its verdict cannot count and
    // shows the configuration that makes a host spawn one instead.
    let life = section(&guide, "## The life of a task");
    let flat = life.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(flat.contains("host-spawned reviewer"), "{life}");
    assert!(flat.contains("a lead or the root"), "{life}");
    assert!(flat.contains("review = \"sonnet\""), "{life}");
    // Every link into the guide or the start page names one heading there (a `#` line in a code
    // block is not one), and no heading of theirs comes twice.
    let start = std::fs::read_to_string(root.join("docs/START.md")).unwrap();
    let targets = [("GUIDE.md", anchors(&guide)), ("START.md", anchors(&start))];
    for (page, anchors) in &targets {
        for (i, a) in anchors.iter().enumerate() {
            assert!(!anchors[..i].contains(a), "docs/{page} has #{a} twice");
        }
    }
    let mut docs = vec![root.join("README.md"), root.join("CONTRIBUTING.md")];
    for entry in std::fs::read_dir(root.join("docs")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "md") {
            docs.push(path);
        }
    }
    for doc in docs {
        let text = std::fs::read_to_string(&doc).unwrap();
        for (page, anchors) in &targets {
            let link = format!("{page}#");
            for (i, _) in text.match_indices(&link) {
                let rest = &text[i + link.len()..];
                // `)` ends a Markdown link, white space a bare one.
                let ends = |c: char| c == ')' || c.is_whitespace();
                let anchor = rest.split(ends).next().unwrap().to_string();
                assert!(
                    anchors.contains(&anchor),
                    "{} links to {link}{anchor}, which has no heading",
                    doc.display()
                );
            }
        }
    }
}

/// The text drawings of `setup --guide` stand in the public texts as SETUP-GUIDE.md has them.
#[test]
fn the_text_drawings_are_the_setup_guides() {
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs");
    let read = |page: &str| std::fs::read_to_string(docs.join(page)).unwrap();
    let guide = read("SETUP-GUIDE.md");
    let block = |title: &str| {
        let from = guide
            .find(&format!("```text\n{title}\n"))
            .unwrap_or_else(|| panic!("SETUP-GUIDE.md has no drawing {title:?}"));
        let end = from + guide[from..].find("\n```\n").unwrap();
        guide[from..end + "\n```\n".len()].to_string()
    };
    let who = block("Who is who, and whom do I talk to?");
    let place = block("Where does it run, and who pays?");
    for (page, drawing) in [
        ("START.md", &who),
        ("START.md", &place),
        ("FIRST-DAY.md", &who),
    ] {
        assert!(
            read(page).contains(drawing),
            "docs/{page} differs from SETUP-GUIDE.md:\n{drawing}"
        );
    }
}

/// The anchors of `text`'s headings, code blocks skipped.
fn anchors(text: &str) -> Vec<String> {
    let mut in_code = false;
    text.lines()
        .filter(|l| {
            in_code ^= l.starts_with("```");
            !in_code && l.starts_with('#')
        })
        .map(slug)
        .collect()
}

/// GitHub's anchor for a heading line: lowercase, punctuation dropped, spaces to dashes.
fn slug(heading: &str) -> String {
    heading
        .trim_start_matches('#')
        .trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == ' ' || *c == '-' || *c == '_')
        .map(|c| if c == ' ' { '-' } else { c })
        .collect()
}
