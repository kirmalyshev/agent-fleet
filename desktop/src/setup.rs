//! Reads this computer's facts and carries out a `local::Start`. A failed start takes back
//! what it wrote: only files this run created, the services it started with them.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::local::{self, Facts, Follow, Os, Service, Start};

/// How long a new hub may take to answer.
const HUB_WITHIN: Duration = Duration::from_secs(30);
/// How long a login shell may take to say its `PATH`.
const SHELL_WITHIN: Duration = Duration::from_secs(10);

/// The folder of the AppImage this app runs from.
fn appimage() -> Option<String> {
    let dir = std::env::var("APPDIR").ok()?;
    let exe = std::env::current_exe().ok()?;
    // Only when the app is inside it: a person's own `APPDIR` is none of this.
    (dir.len() > 1 && exe.starts_with(&dir)).then_some(dir)
}

/// Every program the app starts is made here: it runs as if the person had started it.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    if let Some(appdir) = appimage() {
        for (name, value) in std::env::vars_os() {
            match value.to_str().and_then(|v| local::outside(&appdir, v)) {
                Some(Some(rest)) => drop(command.env(name, rest)),
                Some(None) => drop(command.env_remove(name)),
                None => {}
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            command.current_dir(home);
        }
    }
    command
}

/// Runs a command, giving what it wrote to stderr when it fails.
fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let out = command(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    Err(format!(
        "{program} {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

/// What the person's login shell has in its environment. A start file that waits for input, or
/// leaves a job holding the pipe, costs ten seconds and not the app.
fn shell_env(shell: &str) -> Option<String> {
    let mut child = command(shell)
        // `env`, not `$PATH`: every shell writes it the same way.
        .args(["-ilc", "/usr/bin/env"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let (send, got) = mpsc::channel();
    std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = out.read_to_end(&mut text);
        let _ = send.send(text);
    });
    let text = got.recv_timeout(SHELL_WITHIN);
    let _ = child.kill();
    let _ = child.wait();
    Some(String::from_utf8_lossy(&text.ok()?).into_owned())
}

/// The `PATH` of the person's login shell, else the app's own.
fn login_path() -> String {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    shell_env(&shell)
        .as_deref()
        .and_then(|env| {
            env.lines()
                .filter_map(|l| l.strip_prefix("PATH="))
                .next_back()
        })
        .map_or_else(own_path, str::to_string)
}

fn own_path() -> String {
    let path = std::env::var("PATH").unwrap_or_default();
    match appimage().and_then(|dir| local::outside(&dir, &path)) {
        Some(rest) => rest.unwrap_or_default(),
        None => path,
    }
}

fn on_path(path: &str, name: &str) -> Option<PathBuf> {
    path.split(':')
        .filter(|d| d.starts_with('/'))
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
}

pub fn facts(hub_answers: bool) -> Result<Facts, String> {
    let os = match std::env::consts::OS {
        "linux" => Os::Linux,
        "macos" => Os::Mac,
        _ => return Err("A fleet runs on macOS and Linux only. Connect to one instead.".into()),
    };
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("no home folder")?;
    // The folders the fleet itself uses (`directories::ProjectDirs` of "agent-fleet").
    let (config, data) = match os {
        Os::Mac => {
            let dir = home.join("Library/Application Support/agent-fleet");
            (dir.clone(), dir)
        }
        Os::Linux => {
            let xdg = |var: &str, or: &str| {
                std::env::var_os(var)
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                    .unwrap_or_else(|| home.join(or))
                    .join("agent-fleet")
            };
            (
                xdg("XDG_CONFIG_HOME", ".config"),
                xdg("XDG_DATA_HOME", ".local/share"),
            )
        }
    };
    let path = login_path();
    // Homebrew's path that stays across upgrades comes first.
    let installed = [
        "/opt/homebrew/opt",
        "/usr/local/opt",
        "/home/linuxbrew/.linuxbrew/opt",
    ]
    .iter()
    .map(|p| Path::new(p).join("agent-fleet/bin/agent-fleet"))
    .find(|p| p.is_file())
    .or_else(|| on_path(&path, "agent-fleet"))
    .or_else(|| {
        [".cargo/bin", ".local/bin"]
            .map(|d| home.join(d).join("agent-fleet"))
            .into_iter()
            .find(|p| p.is_file())
    });
    let carried = carried();
    // `host-install` writes a system unit for the host.
    let system = PathBuf::from("/etc/systemd/system").join(local::names(Os::Linux)[1]);
    Ok(Facts {
        services: local::service_files(os, &home)
            .into_iter()
            .chain((os == Os::Linux).then_some(system))
            // Any entry, a dead link too: it is someone's.
            .filter(|p| p.symlink_metadata().is_ok())
            .collect(),
        port_taken: TcpListener::bind(("127.0.0.1", local::PORT)).is_err(),
        herdr: on_path(&path, "herdr").is_some(),
        tmux: on_path(&path, "tmux").is_some(),
        fleet_toml: text(&config.join("fleet.toml"))?,
        hub_file: text(&data.join("hub"))?,
        os,
        home,
        config,
        data,
        path,
        hub_answers,
        installed,
        carried,
    })
}

/// A file's text, `None` only when there is no file. One that cannot be read is not absent: it
/// stops the start, so that nothing is taken over or written over.
fn text(file: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", file.display())),
    }
}

/// The agent-fleet the app carries stands beside the app.
fn carried() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("agent-fleet")))
        .filter(|p| p.is_file())
}

fn version_of(binary: &Path) -> Result<String, String> {
    run(&binary.display().to_string(), &["--version"])
}

/// The same file, through any links (`/bin` is one to `/usr/bin` on most systems).
pub fn same(a: &Path, b: &Path) -> bool {
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// The agent-fleet the app's services run, when it came with the app, and what it printed.
#[derive(Serialize, Deserialize)]
struct Installed {
    binary: PathBuf,
    version: String,
    /// It was replaced, and the services still run the old one.
    #[serde(default)]
    restart: bool,
}

pub fn remember(record: &Path, binary: &Path) -> Result<(), String> {
    note(record, binary, false)
}

fn note(record: &Path, binary: &Path, restart: bool) -> Result<(), String> {
    let say = |e: std::io::Error| format!("{}: {e}", record.display());
    let noted = Installed {
        binary: binary.to_path_buf(),
        version: version_of(binary)?,
        restart,
    };
    let json = serde_json::to_vec_pretty(&noted).map_err(|e| e.to_string())?;
    if let Some(dir) = record.parent() {
        fs::create_dir_all(dir).map_err(say)?;
    }
    fs::write(record, json).map_err(say)
}

/// After an update of the app: the services get the agent-fleet it carries now. Neither follows
/// by itself (a packaged build has no clone to judge a new binary with), so both are restarted,
/// which leaves the agents.
pub fn upgrade(record: &Path) -> Result<(), String> {
    let (Some(noted), Some(from)) = (text(record)?, carried()) else {
        return Ok(());
    };
    let noted: Installed =
        serde_json::from_str(&noted).map_err(|e| format!("{}: {e}", record.display()))?;
    if !noted.binary.is_file() {
        return Ok(());
    }
    let package = same(&noted.binary, &from);
    match local::follow(
        package,
        noted.restart,
        &noted.version,
        &version_of(&noted.binary)?,
        &version_of(&from)?,
    ) {
        Follow::Leave => return Ok(()),
        Follow::Restart => {}
        Follow::Replace => {
            replace(&from, &noted.binary)?;
            note(record, &noted.binary, true)?;
        }
    }
    let os = if cfg!(target_os = "macos") {
        Os::Mac
    } else {
        Os::Linux
    };
    let manager = Manager::new(os)?;
    for name in local::names(os) {
        manager.restart(name)?;
    }
    // Cleared last, so that a restart that failed is tried at the next start.
    remember(record, &noted.binary)
}

/// Written beside it and renamed over: a half-written program is never at the path.
fn replace(from: &Path, to: &Path) -> Result<(), String> {
    let new = to.with_extension("app-update");
    let say = |e: std::io::Error| format!("{}: {e}", new.display());
    // Left by a run that was cut off: the name is the app's.
    if let Err(e) = fs::remove_file(&new)
        && e.kind() != ErrorKind::NotFound
    {
        return Err(say(e));
    }
    let mut source = File::open(from).map_err(say)?;
    let mut made = Vec::new();
    std::io::copy(&mut source, &mut create(&new, 0o755, &mut made)?).map_err(say)?;
    fs::rename(&new, to).map_err(say)
}

/// The hub's token, to open its board signed in.
pub fn token(data: &Path) -> Option<String> {
    let token = fs::read_to_string(data.join("token")).ok()?;
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_string())
}

/// Creates a file that does not exist, and remembers it.
fn create(file: &Path, mode: u32, made: &mut Vec<PathBuf>) -> Result<File, String> {
    let say = |e: std::io::Error| format!("{}: {e}", file.display());
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).map_err(say)?;
    }
    let mut open = OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, mode);
    #[cfg(not(unix))]
    let _ = mode;
    let out = open.open(file).map_err(say)?;
    made.push(file.to_path_buf());
    Ok(out)
}

/// The services' commands: systemd's user instance, or launchd's session.
struct Manager {
    os: Os,
    domain: String,
}

impl Manager {
    /// Fails where the services could not be started, before anything is written.
    fn new(os: Os) -> Result<Manager, String> {
        let domain = match os {
            Os::Linux => {
                run("systemctl", &["--user", "show-environment"])?;
                String::new()
            }
            Os::Mac => format!("gui/{}", run("id", &["-u"])?.trim()),
        };
        Ok(Manager { os, domain })
    }

    /// Does the manager know a service of this name already, from wherever?
    fn knows(&self, name: &str) -> bool {
        match self.os {
            Os::Linux => run("systemctl", &["--user", "cat", name]).is_ok(),
            Os::Mac => run("launchctl", &["print", &format!("{}/{name}", self.domain)]).is_ok(),
        }
    }

    fn start(&self, services: [&Service; 2]) -> Result<(), String> {
        match self.os {
            Os::Linux => {
                run("systemctl", &["--user", "daemon-reload"])?;
                let [hub, host] = local::names(self.os);
                run("systemctl", &["--user", "enable", "--now", hub, host])?;
            }
            Os::Mac => {
                for s in services {
                    let file = s.file.display().to_string();
                    run("launchctl", &["bootstrap", &self.domain, &file])?;
                }
            }
        }
        Ok(())
    }

    /// Starts a running service again; a stopped one stays stopped.
    fn restart(&self, name: &str) -> Result<(), String> {
        if !self.running(name) {
            return Ok(());
        }
        match self.os {
            Os::Linux => run("systemctl", &["--user", "try-restart", name]),
            Os::Mac => run(
                "launchctl",
                &["kickstart", "-k", &format!("{}/{name}", self.domain)],
            ),
        }
        .map(drop)
    }

    /// Stops what `start` may have started. Best effort: the failure to report is the start's.
    fn stop(&self) {
        let [hub, host] = local::names(self.os);
        match self.os {
            Os::Linux => drop(run("systemctl", &["--user", "disable", "--now", hub, host])),
            Os::Mac => {
                for name in [hub, host] {
                    let _ = run(
                        "launchctl",
                        &["bootout", &format!("{}/{name}", self.domain)],
                    );
                }
            }
        }
    }

    fn running(&self, name: &str) -> bool {
        match self.os {
            Os::Linux => run("systemctl", &["--user", "is-active", "--quiet", name]).is_ok(),
            Os::Mac => run("launchctl", &["print", &format!("{}/{name}", self.domain)])
                .is_ok_and(|out| out.contains("state = running")),
        }
    }
}

/// Carries the plan out, waiting until the hub answers (`answers`) and the host stays up.
pub fn start(facts: &Facts, plan: &Start, answers: impl Fn() -> bool) -> Result<(), String> {
    let manager = Manager::new(facts.os)?;
    if let Some(name) = local::names(facts.os).iter().find(|n| manager.knows(n)) {
        return Err(format!(
            "A service {name} exists already; the app changes nothing."
        ));
    }
    let mut made = Vec::new();
    if let Err(why) = write_and_start(facts, plan, &manager, &mut made) {
        // Stop only services made here: both files are this run's.
        if [&plan.hub, &plan.host]
            .iter()
            .all(|s| made.contains(&s.file))
        {
            manager.stop();
        }
        for file in made.iter().rev() {
            let _ = fs::remove_file(file);
        }
        return Err(why);
    }
    let until = Instant::now() + HUB_WITHIN;
    while !answers() {
        if Instant::now() > until {
            return Err(format!(
                "Both services are set up, but the hub does not answer. {}",
                log_hint(facts.os, 0)
            ));
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    // A host that cannot run exits at once and is started again: give it time to show that.
    std::thread::sleep(Duration::from_secs(3));
    if !manager.running(local::names(facts.os)[1]) {
        return Err(format!(
            "The hub runs, but the host does not stay up{}. {} The board is at 127.0.0.1:{}.",
            if plan.use_tmux {
                ""
            } else {
                " (is herdr running?)"
            },
            log_hint(facts.os, 1),
            local::PORT,
        ));
    }
    Ok(())
}

fn log_hint(os: Os, which: usize) -> String {
    let name = local::names(os)[which];
    match os {
        Os::Linux => format!("See: journalctl --user -u {name}"),
        Os::Mac => format!("See: ~/Library/Logs/{name}.log"),
    }
}

fn write_and_start(
    facts: &Facts,
    plan: &Start,
    manager: &Manager,
    made: &mut Vec<PathBuf>,
) -> Result<(), String> {
    if let Some(from) = &plan.copy_from {
        let mut from = File::open(from).map_err(|e| format!("{}: {e}", from.display()))?;
        let mut to = create(&plan.binary, 0o755, made)?;
        std::io::copy(&mut from, &mut to).map_err(|e| format!("{}: {e}", plan.binary.display()))?;
    }
    // Writes the commented templates, and never over a file. It names the agent programs it
    // finds, so it gets the login shell's `PATH`.
    let init = command(&plan.binary)
        .arg("init")
        .env("PATH", &facts.path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", plan.binary.display()))?;
    if !init.status.success() {
        let why = String::from_utf8_lossy(&init.stderr);
        return Err(format!("agent-fleet init: {}", why.trim()));
    }
    if plan.use_tmux {
        let file = facts.config.join("fleet.toml");
        let say = |e: std::io::Error| format!("{}: {e}", file.display());
        // Only reached when there was none before `init`: a top-level key goes above its tables.
        let written = text(&file)?.unwrap_or_default();
        fs::write(&file, format!("mux = \"tmux\"\n{written}")).map_err(say)?;
    }
    for service in [&plan.hub, &plan.host] {
        create(&service.file, 0o644, made)?
            .write_all(service.text.as_bytes())
            .map_err(|e| format!("{}: {e}", service.file.display()))?;
    }
    manager.start([&plan.hub, &plan.host])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_cannot_be_read_is_not_taken_for_none() {
        let dir = std::env::temp_dir().join(format!("agent-fleet-desktop-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("fleet.toml");
        assert_eq!(text(&file), Ok(None));
        fs::write(&file, b"mux = \"tmux\"\n# \xff\n").unwrap();
        assert!(text(&file).unwrap_err().contains("fleet.toml"));
        // A folder in its place is not "no file" either.
        assert!(text(&dir).is_err());
        fs::remove_file(&file).unwrap();
        fs::remove_dir(&dir).unwrap();
    }
}
