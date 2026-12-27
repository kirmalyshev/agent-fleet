fn main() {
    shown_name();
    tauri_build::build()
}

/// Writes what the bundler reads the shown name from, out of the file `name`.
fn shown_name() {
    println!("cargo:rerun-if-changed=name");
    println!("cargo:rerun-if-changed=generated");
    let name = std::fs::read_to_string("name").expect("the file `name`");
    let name = name.trim();
    let write = |file: &str, text: String| {
        std::fs::write(format!("generated/{file}"), text).expect("generated/");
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
