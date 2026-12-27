use std::path::Path;

use super::*;

#[test]
fn no_two_projects_share_a_token_file() {
    let name = |url| {
        let file = token_file(Path::new("/c"), url).unwrap();
        file.file_name().unwrap().to_str().unwrap().to_string()
    };
    let all = [
        "https://h.example/a-b/c",
        "https://h.example/a/b-c",
        "https://h.example/a/b/c",
        "https://h.example/a-b-c",
        "https://h.example:8443/a-b/c",
        "https://g.example/a-b/c",
    ];
    let names: std::collections::BTreeSet<_> = all.iter().map(|u| name(u)).collect();
    assert_eq!(names.len(), all.len(), "{names:?}");
    assert_eq!(name("https://H.example/Team/App.git"), "h.example+team+app");
}

#[test]
fn the_offered_address_drops_sshs_port_and_any_user() {
    for (origin, url) in [
        (
            "git@h.example:group/sub/app.git",
            "https://h.example/group/sub/app",
        ),
        ("h.example:group/app", "https://h.example/group/app"),
        (
            "ssh://git@h.example:2222/group/app.git",
            "https://h.example/group/app",
        ),
        (
            "https://me:secret@h.example:8443/group/app.git",
            "https://h.example:8443/group/app",
        ),
        (
            "http://127.0.0.1:8080/group/app",
            "http://127.0.0.1:8080/group/app",
        ),
    ] {
        assert_eq!(offered_url(origin).as_deref(), Some(url), "{origin}");
    }
    for none in ["/srv/git/app.git", "../app", "file:///srv/app.git"] {
        assert_eq!(offered_url(none), None, "{none}");
    }
}

/// The printed line, pasted into each shell that is here, writes the token and nothing else, for
/// this user alone, and leaves a file that is there as it was.
#[test]
fn the_printed_command_writes_the_token_from_any_shell() {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;
    for shell in ["bash", "zsh", "sh"] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a folder's").join("h+a+b");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let run = |token: &str| {
            let child = std::process::Command::new(shell)
                .args(["-c", &token_command(&file)])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn();
            // Not every machine has zsh.
            let Ok(mut child) = child else { return false };
            writeln!(child.stdin.take().unwrap(), "{token}").unwrap();
            child.wait_with_output().unwrap();
            true
        };
        if !run("first") {
            continue;
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "first", "{shell}");
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{shell}");
        run("second");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "first", "{shell}");
    }
}

#[tokio::test]
async fn a_missing_token_is_said_once_a_day() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("fleet.toml"),
        format!(
            "[forge.\"o/r\"]\nkind = \"gitlab\"\nurl = \"https://h.invalid/o/r\"\ntoken_file = \"{}/none\"\n",
            dir.path().display()
        ),
    )
    .unwrap();
    let said = dir.path().join("said");
    let look = |said| crate::forge::server_findings(dir.path(), said);
    let first = look(Some(&said)).await;
    assert!(first.len() == 1 && first[0].0, "{first:?}");
    assert!(first[0].2.contains("no token yet"), "{first:?}");
    assert_eq!(look(Some(&said)).await, []);
    assert_eq!(look(None).await.len(), 1);
}
