fn main() {
    shown_name();
    tauri_build::build()
}

/// Writes what the bundler reads the shown name from, out of the file `name`.
fn shown_name() {
    println!("cargo:rerun-if-changed=name");
    let name = std::fs::read_to_string("name").expect("the file `name`");
    let name = name.trim();
    // Watched, so that a removed one comes back. A written file takes the time of `name`: one newer
    // than this run would make cargo run it, and build the app, once more.
    let since = std::fs::metadata("name").and_then(|m| m.modified());
    let since = since.expect("the file `name`");
    let write = |file: &str, text: String| {
        let path = format!("generated/{file}");
        println!("cargo:rerun-if-changed={path}");
        if std::fs::read_to_string(&path).is_ok_and(|old| old == text) {
            return;
        }
        std::fs::write(&path, text).expect("generated/");
        let file = std::fs::File::options().write(true).open(&path);
        file.and_then(|f| f.set_modified(since))
            .expect("generated/");
    };
    std::fs::create_dir_all("generated").expect("generated/");
    // Tauri's own entry, with this `Name`.
    write(
        "agent-fleet.desktop",
        format!(
            "[Desktop Entry]\nCategories={{{{categories}}}}\n{{{{#if comment}}}}\n\
             Comment={{{{comment}}}}\n{{{{/if}}}}\nExec={{{{exec}}}}{{{{exec_arg}}}}\n\
             StartupWMClass={{{{exec}}}}\nIcon={{{{icon}}}}\nName={name}\nTerminal=false\n\
             Type=Application\n{{{{#if mime_type}}}}\nMimeType={{{{mime_type}}}}\n{{{{/if}}}}\n"
        ),
    );
    write(
        "InfoPlist.strings",
        format!("CFBundleDisplayName = \"{name}\";\nCFBundleName = \"{name}\";\n"),
    );
}
