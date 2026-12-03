//! The README's animated diagrams: each GIF exists, is small, and sits under its heading.

use std::path::Path;

/// (heading, gif file) — the README section each diagram illustrates.
const DIAGRAMS: &[(&str, &str)] = &[
    ("## How it works", "hub-and-hosts.gif"),
    ("## How it works", "doorbell.gif"),
    ("## How it works", "claim.gif"),
    ("## How a task is routed", "routing.gif"),
    ("## The life of a task", "task-life.gif"),
    ("## When an agent stops", "agent-states.gif"),
    ("### Clean up worktrees", "cleanup.gif"),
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
