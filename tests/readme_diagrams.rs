//! The README is a short front page: its animated diagrams sit under their headings, and the
//! manual it links to keeps every section that moved out of it.

use std::path::Path;

/// (heading, gif file) — the README section each diagram illustrates.
const DIAGRAMS: &[(&str, &str)] = &[
    ("# agent-fleet", "hub-and-hosts.gif"),
    ("## How it works", "claim.gif"),
    ("## How it works", "routing.gif"),
    ("## How it works", "task-life.gif"),
    ("## How it works", "doorbell.gif"),
    ("## How it works", "agent-states.gif"),
    ("## How it works", "cleanup.gif"),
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

/// The README text under `heading`, up to the next heading of any level (code blocks skipped).
fn section(readme: &str, heading: &str) -> String {
    let mut lines = readme.lines().skip_while(|l| *l != heading);
    assert!(lines.next().is_some(), "README has no heading {heading:?}");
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

#[test]
fn each_diagram_is_a_small_gif_under_its_heading() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let readme = std::fs::read_to_string(root.join("README.md")).unwrap();
    for (heading, gif) in DIAGRAMS {
        let link = format!("](docs/images/{gif})");
        let body = section(&readme, heading);
        let at = body
            .find(&link)
            .unwrap_or_else(|| panic!("{gif} is not linked under {heading:?}"));
        let alt_start = body[..at].rfind("![").expect("an image link");
        let alt = &body[alt_start + 2..at];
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
    for (_, gif) in DIAGRAMS {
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
    // Every link into the guide names a heading the guide has (a `#` line in a code block is
    // not one).
    let mut in_code = false;
    let anchors: Vec<String> = guide
        .lines()
        .filter(|l| {
            in_code ^= l.starts_with("```");
            !in_code && l.starts_with('#')
        })
        .map(slug)
        .collect();
    let mut docs = vec![root.join("README.md"), root.join("CONTRIBUTING.md")];
    for entry in std::fs::read_dir(root.join("docs")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "md") {
            docs.push(path);
        }
    }
    for doc in docs {
        let text = std::fs::read_to_string(&doc).unwrap();
        for (i, _) in text.match_indices("GUIDE.md#") {
            let anchor: String = text[i + 9..].chars().take_while(|c| *c != ')').collect();
            assert!(
                anchors.contains(&anchor),
                "{} links to GUIDE.md#{anchor}, which has no heading",
                doc.display()
            );
        }
    }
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
