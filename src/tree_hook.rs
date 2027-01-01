//! What the fleet writes into an agent's tree for a guard hook a program reads there, and the
//! program that hook starts. A file of someone else's is never overwritten.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

/// The file the hook starts: this binary, named by its full path so that nothing earlier on the
/// agent's `PATH` can stand in for it.
pub(crate) fn guard_program() -> Result<PathBuf> {
    // A test's spawn names a file every machine has, outside what the sandbox writes.
    let exe = if cfg!(test) {
        PathBuf::from("/usr/bin/env")
    } else {
        crate::cmdline::this_exe()?
    };
    installed(&exe)
}

/// The place of the program file `exe` that stays when it is installed again.
pub(crate) fn installed(exe: &Path) -> Result<PathBuf> {
    let real = exe
        .canonicalize()
        .with_context(|| format!("find the guard's program {}", exe.display()))?;
    // A Homebrew install: the resolved path is gone after the next `brew upgrade`.
    Ok(crate::cmdline::homebrew_opt(&real).unwrap_or(real))
}

/// Refuses a guard's program the agent could write, remove or replace: one in the tree, in a
/// temp folder, in the agent's own or in Grok's.
pub(crate) fn out_of_reach(
    program: &Path,
    tree: &Path,
    env: &BTreeMap<String, String>,
) -> Result<()> {
    let written = ["TMPDIR", "GROK_HOME"]
        .iter()
        .filter_map(|k| env.get(*k).map(PathBuf::from));
    let temps = ["/tmp", "/var/tmp", "/private/var/folders"].map(PathBuf::from);
    for folder in written.chain(temps).chain([tree.to_path_buf()]) {
        // As given and as resolved: on macOS `/tmp` is a link into `/private`.
        let real = folder.canonicalize().unwrap_or_else(|_| folder.clone());
        if program.starts_with(&folder) || program.starts_with(&real) {
            bail!(
                "{} is under {}, which the agent writes: it could replace the guard. Run the \
                 host from an installed agent-fleet",
                program.display(),
                real.display()
            );
        }
    }
    Ok(())
}

/// Writes `body` to `path` unless a file is there that `ours` does not know.
pub(crate) fn place(path: &Path, body: &str, ours: impl Fn(&str) -> bool) -> Result<()> {
    match std::fs::read_to_string(path) {
        Ok(old) if old == body => return Ok(()),
        Ok(old) if ours(&old) => {}
        Ok(_) => bail!("{} exists and is not the fleet's", path.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(path.parent().context("the file has no folder")?)?;
        }
        Err(e) => return Err(e).context(format!("read {}", path.display())),
    }
    std::fs::write(path, body).with_context(|| format!("write {}", path.display()))
}

/// Appends the hook's line to a person's `info/exclude`. The file is never rewritten, and only
/// a missing one reads as empty.
pub(crate) fn exclude_hook(exclude: &Path, file_name: &str) -> Result<()> {
    use std::io::Write as _;
    let said = match std::fs::read(exclude) {
        Ok(said) => said,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    let line = format!("/{file_name}");
    if said.split(|&b| b == b'\n').any(|l| l == line.as_bytes()) {
        return Ok(());
    }
    let gap = if said.is_empty() || said.ends_with(b"\n") {
        ""
    } else {
        "\n"
    };
    std::fs::create_dir_all(exclude.parent().context("info/exclude has no folder")?)?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(exclude)?;
    file.write_all(format!("{gap}{line}\n").as_bytes())?;
    Ok(())
}
