//! `scripts/sign/macos.sh` with stand-ins for the Mac's tools: the image gets its size from the
//! files, and a failed `hdiutil` says how much room there was.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

fn tool(bin: &Path, name: &str, body: &str) {
    let path = bin.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A dry run over an app of `mb` MB; `create` is what `hdiutil create` does. What the run said,
/// the arguments of `hdiutil create`, and whether an image's folder was left.
fn dry_run(mb: usize, create: &str) -> (Output, String, bool) {
    let dir = tempfile::tempdir().unwrap();
    let (bin, kit) = (dir.path().join("bin"), dir.path().join("kit"));
    std::fs::create_dir_all(kit.join("unsigned")).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let app = dir.path().join("made/agent-fleet.app/Contents/MacOS");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(app.join("agent-fleet"), vec![7u8; mb << 20]).unwrap();
    std::fs::write(kit.join("unsigned/a.dmg"), "unsigned").unwrap();
    tool(&bin, "uname", "echo Darwin");
    tool(&bin, "codesign", "exit 0");
    tool(&bin, "plist", "echo app");
    tool(&bin, "shasum", "[ \"$4\" != - ] || cat >/dev/null");
    tool(
        &bin,
        "mount",
        "echo '/dev/disk9s1 on /Volumes/other (hfs, local, mounted by somebody)'",
    );
    // The last argument of `attach` is the folder, of `create` the image.
    tool(
        &bin,
        "hdiutil",
        &format!(
            "for last; do :; done\ncase $1 in\n\
             attach) cp -R \"$MADE/agent-fleet.app\" \"$last/\" ;;\n\
             detach) rm -r \"$2/agent-fleet.app\" ;;\n\
             create) echo \"$*\" >\"$MADE/create\"; {create} ;;\nesac"
        ),
    );
    std::fs::write(kit.join("unsigned/SHA256SUMS"), "0  a.dmg\n").unwrap();
    let script = include_str!("../scripts/sign/macos.sh");
    assert!(script.contains("/usr/libexec/PlistBuddy"));
    let copy = dir.path().join("macos.sh");
    std::fs::write(&copy, script.replace("/usr/libexec/PlistBuddy", "plist")).unwrap();
    let path = std::env::var("PATH").unwrap();
    let out = Command::new("bash")
        .arg(&copy)
        .arg("--dry-run")
        .arg(&kit)
        .env("PATH", format!("{}:{path}", bin.display()))
        .env("MADE", dir.path().join("made"))
        .env("SIGN_IDENTITY", "nobody")
        .output()
        .unwrap();
    let made = std::fs::read_to_string(dir.path().join("made/create")).unwrap_or_default();
    (out, made, kit.join("dry-run").exists())
}

#[test]
fn the_image_has_room_for_its_files_and_a_quarter_more() {
    // Under 200 MB the free room is 50 MB, above it a quarter.
    for (mb, size) in [(3, "-size 54m "), (240, "-size 301m ")] {
        let (out, create, left) = dry_run(mb, "echo image >\"$last\"");
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{said}");
        assert!(create.contains(size), "{create}");
        assert!(left && !said.contains("The disk:"), "{said}");
    }
}

#[test]
fn a_failed_image_says_what_room_there_was_and_stays_a_failure() {
    let (out, _, left) = dry_run(3, "echo 'No space left on device' >&2; exit 1");
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{said}");
    for part in [
        "No space left on device",
        "The files for the image:",
        "The disk:",
        "/dev/disk9s1 on /Volumes/other\n",
        "Failed: hdiutil create",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert!(!said.contains("somebody") && !left, "{said}");
}
