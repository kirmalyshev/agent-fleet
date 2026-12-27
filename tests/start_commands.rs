//! `scripts/start-commands.py` (#2221): docs/START.md against this build, and what it refuses.

use std::path::Path;
use std::process::Command;

/// What the script says of `text` (START.md when none), and whether it passed.
fn check(text: Option<&str>) -> (bool, String) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut script = Command::new("python3");
    script
        .arg(root.join("scripts/start-commands.py"))
        .arg(env!("CARGO_BIN_EXE_agent-fleet"))
        .current_dir(root);
    let dir = tempfile::tempdir().unwrap();
    if let Some(text) = text {
        let file = dir.path().join("t.md");
        std::fs::write(&file, text).unwrap();
        script.arg(file);
    }
    let out = script.output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[test]
fn every_command_of_the_start_page_is_one_this_build_knows() {
    let (ok, said) = check(None);
    assert!(ok, "{said}");
}

#[test]
fn a_made_up_flag_or_subcommand_is_named_with_its_line() {
    let (ok, said) = check(Some(concat!(
        "Run `agent-fleet ps --frob` now.\n",
        "\n",
        "```sh\n",
        "agent-fleet ask frob\n",
        "ssh u@h \"~/.cargo/bin/agent-fleet frob; agent-fleet ps\"\n",
        "agent-fleet ask <task> \"a question\"  # agent-fleet nope\n",
        "agent-fleet tell <agent> FYI o/r#1 \\\n",
        "  \"text\"\n",
        "```\n",
        "<!-- needs agent-fleet 999.0.0 -->\n",
        "`agent-fleet nope`\n",
    )));
    assert!(!ok, "{said}");
    for bad in [
        ":1: agent-fleet ps --frob: no flag `--frob` of `ps`",
        ":4: agent-fleet ask frob: no subcommand `frob`",
        ":5: agent-fleet frob: no subcommand `frob`",
    ] {
        assert!(said.contains(bad), "{bad}\n{said}");
    }
    assert!(said.contains("3 unknown"), "{said}");
}
