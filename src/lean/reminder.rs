//! After a compaction a claude has only its own summary of the brief. A `SessionStart` hook of
//! the spawn's settings then names the brief's file again (`hook brief`). It costs one line in
//! the context and no turn. No other program is given it.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::cmdline::sh_quote;

const MATCHER: &str = "compact";
const WORD: &str = " hook brief ";

/// Where the spawn writes the brief of the agent whose scratch `scratch` is.
pub(crate) fn brief_path(scratch: &Path) -> PathBuf {
    scratch.join(super::BRIEF_DIR).join("brief.md")
}

/// What `hook brief <file>` says; `None`: there is no such file, and it says nothing.
pub(crate) fn words(file: &Path) -> Option<String> {
    file.is_file().then(|| {
        format!(
            "Your context was compacted. Your brief is the file {}: read it again for its \
             rules. What you were told after it, and what you have done since, counts more.",
            file.display()
        )
    })
}

/// Adds the entry for the brief at `file` beside what `SessionStart` holds already.
pub(super) fn add(settings: &mut Value, program: &Path, file: &Path) {
    let entry = entry(program, &sh_quote(&file.to_string_lossy()));
    match settings["hooks"]["SessionStart"].as_array_mut() {
        Some(groups) => groups.push(entry),
        None => settings["hooks"]["SessionStart"] = json!([entry]),
    }
}

/// `program` by its full path, as the guard's entry names it; one from the `PATH` only when that
/// is gone. Whatever fails, it says nothing and stops nothing.
fn entry(program: &Path, file: &str) -> Value {
    let program = sh_quote(&program.to_string_lossy());
    let command = format!(
        "af_b={program}; [ -x \"$af_b\" ] || af_b=$(command -v agent-fleet) || exit 0; \
         \"$af_b\"{WORD}{file} 2>/dev/null || true"
    );
    json!({ "matcher": MATCHER, "hooks": [{ "type": "command", "command": command }] })
}

/// Names `program` in the entry `settings` has already, for a restart; adds none.
pub(super) fn renew(settings: &mut Value, program: &Path) {
    let groups = settings["hooks"]["SessionStart"].as_array_mut();
    for group in groups.into_iter().flatten() {
        let file = group["hooks"][0]["command"]
            .as_str()
            .filter(|c| group["matcher"] == MATCHER && c.starts_with("af_b="))
            .and_then(|c| c.split_once(&format!("\"$af_b\"{WORD}")))
            .and_then(|(_, rest)| rest.strip_suffix(" 2>/dev/null || true"))
            .map(str::to_string);
        if let Some(file) = file {
            *group = entry(program, &file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the entry's command prints when a shell runs it.
    fn run(command: &Value) -> (bool, String) {
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", command["hooks"][0]["command"].as_str().unwrap()])
            .env("PATH", "")
            .output()
            .unwrap();
        (out.status.success(), String::from_utf8(out.stdout).unwrap())
    }

    #[test]
    fn the_words_name_the_file_and_a_missing_one_says_nothing() {
        let d = tempfile::tempdir().unwrap();
        let file = brief_path(d.path());
        assert_eq!(words(&file), None);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "the brief").unwrap();
        let said = words(&file).unwrap();
        assert!(said.contains(&format!("the file {}: read it", file.display())));
        assert!(!said.contains('\n'));
    }

    #[test]
    fn it_stands_beside_the_other_hooks_and_takes_none_away() {
        let herdr = json!({ "matcher": "*", "hooks": [{ "type": "command", "command": "herdr" }] });
        let mut settings = json!({ "hooks": { "SessionStart": [herdr], "Stop": [1] } });
        add(
            &mut settings,
            Path::new("/opt/af"),
            Path::new("/s/brief.md"),
        );
        let start = settings["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(start.len(), 2);
        assert_eq!(start[0], herdr);
        assert_eq!(start[1]["matcher"], "compact");
        assert_eq!(settings["hooks"]["Stop"], json!([1]));
        // Alone where there was none.
        let mut bare = json!({});
        add(&mut bare, Path::new("/opt/af"), Path::new("/s/brief.md"));
        assert_eq!(bare["hooks"]["SessionStart"].as_array().unwrap().len(), 1);
    }

    /// The program is named by its path, so a pane with no `PATH` finds it; a path with a space
    /// and a quote stays one word; a program gone or too old says nothing and exits 0.
    #[test]
    fn the_command_runs_the_named_program_on_the_named_file() {
        let d = tempfile::tempdir().unwrap();
        let program = d.path().join("it's a program");
        std::fs::write(&program, "#!/bin/sh\nprintf '%s|' \"$@\"\n").unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let file = d.path().join("my brief's.md");
        let mut settings = json!({});
        add(&mut settings, &program, &file);
        let group = &settings["hooks"]["SessionStart"][0];
        assert_eq!(
            run(group),
            (true, format!("hook|brief|{}|", file.display()))
        );

        // A restart names the program anew and keeps the file.
        let moved = d.path().join("moved");
        std::fs::rename(&program, &moved).unwrap();
        assert_eq!(run(group), (true, String::new()));
        renew(&mut settings, &moved);
        let group = &settings["hooks"]["SessionStart"][0];
        assert_eq!(
            run(group),
            (true, format!("hook|brief|{}|", file.display()))
        );

        // An older program does not know the word.
        std::fs::write(&moved, "#!/bin/sh\necho unknown >&2\nexit 2\n").unwrap();
        assert_eq!(run(group), (true, String::new()));
    }
}
