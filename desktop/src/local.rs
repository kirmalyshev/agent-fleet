//! "Run the fleet on this computer": what would be done, and the text of the two services.
//! No I/O: `setup.rs` reads the facts and carries the plan out.

use std::path::{Path, PathBuf};

pub const PORT: u16 = 7710;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Os {
    Linux,
    Mac,
}

/// What stands on this computer.
#[derive(Debug, Clone)]
pub struct Facts {
    pub os: Os,
    pub home: PathBuf,
    /// The fleet's config folder (`fleet.toml`) and data folder (token, `hub` file).
    pub config: PathBuf,
    pub data: PathBuf,
    /// The `PATH` of the person's login shell: a window's own is short on macOS.
    pub path: String,
    /// A hub answers on this computer's port.
    pub hub_answers: bool,
    /// Another program listens on the hub's port.
    pub port_taken: bool,
    /// The hub this computer last used, from the data folder's `hub` file.
    pub hub_file: Option<String>,
    /// Service files of the fleet that exist.
    pub services: Vec<PathBuf>,
    /// An `agent-fleet` that is installed already: Homebrew's, else one on the `PATH`.
    pub installed: Option<PathBuf>,
    /// The `agent-fleet` the app carries.
    pub carried: Option<PathBuf>,
    pub herdr: bool,
    pub tmux: bool,
    pub fleet_toml: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Plan {
    /// A fleet runs: connect, start nothing.
    Running,
    Start(Start),
}

#[derive(Debug, PartialEq)]
pub struct Start {
    /// The binary the services run.
    pub binary: PathBuf,
    /// Copy the app's own binary to `binary` first: none is installed.
    pub copy_from: Option<PathBuf>,
    /// There is no herdr, so the new `fleet.toml` says to use tmux.
    pub use_tmux: bool,
    pub hub: Service,
    pub host: Service,
}

#[derive(Debug, PartialEq)]
pub struct Service {
    pub file: PathBuf,
    pub text: String,
}

/// The names of the two services, hub first.
pub fn names(os: Os) -> [&'static str; 2] {
    match os {
        Os::Linux => ["agent-fleet-hub.service", "agent-fleet-host.service"],
        Os::Mac => ["agent-fleet.hub", "agent-fleet.host"],
    }
}

/// Where the two service files stand, hub first.
pub fn service_files(os: Os, home: &Path) -> [PathBuf; 2] {
    names(os).map(|n| match os {
        Os::Linux => home.join(".config/systemd/user").join(n),
        Os::Mac => home.join("Library/LaunchAgents").join(format!("{n}.plist")),
    })
}

/// The multiplexer `fleet.toml` names, if it names one.
fn mux(fleet_toml: &str) -> Option<&str> {
    // Only the lines above the first table are top-level keys.
    fleet_toml
        .lines()
        .map(str::trim)
        .take_while(|l| !l.starts_with('['))
        .find_map(|l| l.strip_prefix("mux")?.trim_start().strip_prefix('='))
        .map(|v| v.split('#').next().unwrap_or_default().trim())
        .map(|v| v.trim_matches(['"', '\'']))
}

/// What a yes would do, or why nothing may be done.
pub fn plan(f: &Facts) -> Result<Plan, String> {
    if f.hub_answers {
        return Ok(Plan::Running);
    }
    if f.port_taken {
        return Err(format!(
            "Another program uses port {PORT}, where the hub listens."
        ));
    }
    let here = ["//127.0.0.1", "//localhost", "//[::1]"];
    if let Some(hub) = f.hub_file.as_deref().map(str::trim)
        && !hub.is_empty()
        && !hub.split(',').any(|u| here.iter().any(|h| u.contains(h)))
    {
        return Err(format!(
            "This computer reports to a fleet whose hub is at {hub}. Connect to it instead."
        ));
    }
    if !f.services.is_empty() {
        let files: Vec<_> = f.services.iter().map(|p| p.display().to_string()).collect();
        let start = match f.os {
            Os::Linux => format!("systemctl --user start {}", names(f.os).join(" ")),
            Os::Mac => format!("launchctl kickstart gui/$(id -u)/{}", names(f.os)[0]),
        };
        return Err(format!(
            "The fleet is set up here already, and the app changes nothing:\n{}\nStart it with: \
             {start}",
            files.join("\n")
        ));
    }
    let (binary, copy_from) = match (&f.installed, &f.carried) {
        (Some(installed), _) => (installed.clone(), None),
        (None, Some(carried)) => (f.home.join(".local/bin/agent-fleet"), Some(carried.clone())),
        (None, None) => {
            return Err(
                "This build of the app carries no agent-fleet, and none is installed.".into(),
            );
        }
    };
    let named = f.fleet_toml.as_deref().and_then(mux);
    let needs_herdr = match named {
        Some("herdr") => true,
        // Every other name is `agent-fleet`'s to judge, also one this app does not know.
        Some(_) => false,
        // An existing fleet.toml is not edited: with none named it means herdr.
        None => f.fleet_toml.is_some() || f.herdr || !f.tmux,
    };
    if needs_herdr && !f.herdr {
        return Err(
            "The agents run in herdr or tmux, and herdr is not installed. Install herdr \
                    (or tmux, with no fleet.toml yet), then try again."
                .into(),
        );
    }
    let use_tmux = f.fleet_toml.is_none() && !needs_herdr;
    // The binary's own folder first: agents call `agent-fleet` by name.
    let path = match binary.parent() {
        Some(dir) if !f.path.split(':').any(|p| Path::new(p) == dir) => {
            format!("{}:{}", dir.display(), f.path)
        }
        _ => f.path.clone(),
    };
    let mut host = vec!["host".to_string()];
    if needs_herdr {
        let socket = f.home.join(".config/herdr/herdr.sock");
        host.extend(["--herdr-socket".into(), socket.display().to_string()]);
    }
    host.extend(["--session".into(), "default".into()]);
    let [hub_file, host_file] = service_files(f.os, &f.home);
    let [hub_name, host_name] = names(f.os);
    let service = |file, name: &str, args: &[String]| Service {
        file,
        text: match f.os {
            Os::Linux => unit(&binary, args, &path),
            Os::Mac => plist(name, &binary, args, &path, &f.home),
        },
    };
    let hub = service(hub_file, hub_name, &["hub".to_string()]);
    let host = service(host_file, host_name, &host);
    Ok(Plan::Start(Start {
        binary,
        copy_from,
        use_tmux,
        hub,
        host,
    }))
}

/// The plan in the words the person says yes to.
pub fn words(plan: &Plan) -> Vec<String> {
    let Plan::Start(s) = plan else {
        return vec!["A fleet runs on this computer already. Connect to it; start nothing.".into()];
    };
    let mut out = Vec::new();
    match &s.copy_from {
        Some(_) => out.push(format!("Install agent-fleet as {}", s.binary.display())),
        None => out.push(format!("Use the agent-fleet at {}", s.binary.display())),
    }
    out.push("Write its settings, where there are none yet".into());
    if s.use_tmux {
        out.push("Run the agents in tmux (herdr is not installed)".into());
    }
    for service in [&s.hub, &s.host] {
        out.push(format!("Create {}", service.file.display()));
    }
    out.push("Start both. They keep running when this window is closed, and start at login".into());
    out
}

/// The version in what `agent-fleet --version` prints.
fn version(printed: &str) -> Option<[u64; 3]> {
    let number = printed.split_whitespace().nth(1)?;
    let mut parts = number.split(['.', '-', '+']).map(|p| p.parse().ok());
    Some([parts.next()??, parts.next()??, parts.next()??])
}

/// What the app does about the agent-fleet its services run, when the app starts.
#[derive(Debug, PartialEq, Eq)]
pub enum Follow {
    Leave,
    /// The package replaced its own binary: the services still run the old one.
    Restart,
    /// The app's copy is older than what the app carries now.
    Replace,
}

/// `package`: the services run the binary that came with the app, where the package put it.
/// Else it is the copy the app made, replaced only while unchanged since (`noted` is what it
/// printed then), and only by a higher version. `pending`: it was replaced, and the services
/// were not restarted yet.
pub fn follow(package: bool, pending: bool, noted: &str, installed: &str, carried: &str) -> Follow {
    if package {
        return if noted == installed {
            Follow::Leave
        } else {
            Follow::Restart
        };
    }
    if noted != installed {
        // What the app carries, but not noted: a replacement that was cut off before the note.
        return if installed == carried {
            Follow::Restart
        } else {
            Follow::Leave
        };
    }
    match (version(installed), version(carried)) {
        (Some(i), Some(c)) if c > i => Follow::Replace,
        _ if pending => Follow::Restart,
        _ => Follow::Leave,
    }
}

/// An AppImage starts the app with its own folders in `PATH`, `LD_LIBRARY_PATH`, `PYTHONHOME`
/// and more. What the app starts must not see them: a system program would load the wrong
/// libraries, and the carried agent-fleet would pass for an installed one, at a path that is
/// gone once the app closes. `None`: the variable is left as it is. `Some(None)`: nothing of it
/// remains.
pub fn outside(appdir: &str, value: &str) -> Option<Option<String>> {
    let inside = |p: &str| {
        p.strip_prefix(appdir)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    value.split(':').any(inside).then(|| {
        let rest: Vec<&str> = value
            .split(':')
            .filter(|p| !p.is_empty() && !inside(p))
            .collect();
        (!rest.is_empty()).then(|| rest.join(":"))
    })
}

/// One word of a systemd command line or assignment.
fn quoted(word: &str) -> String {
    let word = word
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("\"{word}\"")
}

fn unit(binary: &Path, args: &[String], path: &str) -> String {
    let command: Vec<_> = std::iter::once(binary.display().to_string())
        .chain(args.iter().cloned())
        // `$` would be read as a variable in a command line.
        .map(|w| quoted(&w).replace('$', "$$"))
        .collect();
    let what = args.first().map_or("", String::as_str);
    // The host starts the tmux server when there is none, so that server is in the unit's control
    // group. By default systemd ends the whole group when the unit stops, fails or restarts, and
    // every agent in tmux with it.
    let kill = if what == "host" {
        "KillMode=process\n"
    } else {
        ""
    };
    format!(
        "[Unit]\nDescription=agent-fleet {what}\n\n[Service]\nExecStart={}\nEnvironment={}\n\
         Restart=on-failure\nRestartSec=2\n{kill}\n[Install]\nWantedBy=default.target\n",
        command.join(" "),
        quoted(&format!("PATH={path}")),
    )
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn plist(label: &str, binary: &Path, args: &[String], path: &str, home: &Path) -> String {
    let words: String = std::iter::once(binary.display().to_string())
        .chain(args.iter().cloned())
        .map(|w| format!("    <string>{}</string>\n", xml(&w)))
        .collect();
    let log = home.join(format!("Library/Logs/{label}.log"));
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
{words}  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key>
    <string>{}</string>
  </dict>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>StandardErrorPath</key>
  <string>{}</string>
</dict>
</plist>
"#,
        xml(path),
        xml(&log.display().to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh(os: Os) -> Facts {
        Facts {
            os,
            home: "/h".into(),
            config: "/h/.config/agent-fleet".into(),
            data: "/h/.local/share/agent-fleet".into(),
            path: "/usr/bin:/bin".into(),
            hub_answers: false,
            port_taken: false,
            hub_file: None,
            services: Vec::new(),
            installed: None,
            carried: Some("/app/agent-fleet".into()),
            herdr: true,
            tmux: true,
            fleet_toml: None,
        }
    }

    fn start(f: &Facts) -> Start {
        match plan(f) {
            Ok(Plan::Start(s)) => s,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_fleet_that_runs_or_is_set_up_is_not_taken_over() {
        let mut f = fresh(Os::Linux);
        f.hub_answers = true;
        f.port_taken = true;
        assert_eq!(plan(&f), Ok(Plan::Running));
        f.hub_answers = false;
        assert!(plan(&f).unwrap_err().contains("port"));
        for os in [Os::Linux, Os::Mac] {
            let mut f = fresh(os);
            f.services = vec![service_files(os, &f.home)[1].clone()];
            assert!(plan(&f).unwrap_err().contains("set up here already"));
        }
        let mut f = fresh(Os::Linux);
        f.hub_file = Some("http://203.0.113.7:7710\n".into());
        assert!(plan(&f).unwrap_err().contains("203.0.113.7"));
        f.hub_file = Some("http://127.0.0.1:7710\n".into());
        start(&f);
    }

    #[test]
    fn an_installed_fleet_is_used_and_no_second_one_brought() {
        let mut f = fresh(Os::Linux);
        f.installed = Some("/home/linuxbrew/.linuxbrew/opt/agent-fleet/bin/agent-fleet".into());
        let s = start(&f);
        assert_eq!(Some(&s.binary), f.installed.as_ref());
        assert_eq!(s.copy_from, None);
        f.installed = None;
        let s = start(&f);
        assert_eq!(s.binary, Path::new("/h/.local/bin/agent-fleet"));
        assert_eq!(s.copy_from.as_deref(), Some(Path::new("/app/agent-fleet")));
        f.carried = None;
        assert!(plan(&f).is_err());
    }

    #[test]
    fn only_herdr_or_no_multiplexer_named_asks_for_herdr() {
        for name in ["t3code", "one-the-app-does-not-know"] {
            let mut f = fresh(Os::Linux);
            f.herdr = false;
            f.fleet_toml = Some(format!("mux = \"{name}\"\n"));
            let s = start(&f);
            assert!(!s.use_tmux, "{name}");
            assert!(!s.host.text.contains("herdr"), "{name}");
        }
        let mut f = fresh(Os::Linux);
        f.herdr = false;
        f.fleet_toml = Some("mux = \"herdr\"\n".into());
        assert!(plan(&f).unwrap_err().contains("herdr is not installed"));
    }

    #[test]
    fn the_host_gets_herdrs_socket_or_the_new_settings_say_tmux() {
        let mut f = fresh(Os::Linux);
        let s = start(&f);
        assert!(!s.use_tmux);
        assert!(
            s.host
                .text
                .contains(r#""--herdr-socket" "/h/.config/herdr/herdr.sock""#)
        );
        f.herdr = false;
        let s = start(&f);
        assert!(s.use_tmux);
        assert!(!s.host.text.contains("herdr"));
        // Settings that exist are not edited: they say tmux, or herdr is needed.
        f.fleet_toml = Some("mux = \"tmux\" # mine\n[spawn]\n".into());
        assert!(!start(&f).use_tmux);
        f.fleet_toml = Some("# mux = \"tmux\"\n[spawn]\n".into());
        assert!(plan(&f).unwrap_err().contains("herdr"));
        f.fleet_toml = None;
        f.tmux = false;
        assert!(plan(&f).is_err());
    }

    #[test]
    fn a_unit_names_the_binary_and_finds_it_on_its_path() {
        let mut f = fresh(Os::Linux);
        f.home = "/h/a b%".into();
        let s = start(&f);
        assert_eq!(
            s.hub.file,
            Path::new("/h/a b%/.config/systemd/user/agent-fleet-hub.service")
        );
        assert!(
            s.hub
                .text
                .contains(r#"ExecStart="/h/a b%%/.local/bin/agent-fleet" "hub""#)
        );
        assert!(
            s.hub
                .text
                .contains(r#"Environment="PATH=/h/a b%%/.local/bin:/usr/bin:/bin""#)
        );
        assert!(words(&Plan::Start(s)).iter().any(|l| l.contains("Install")));
    }

    #[test]
    fn restarting_the_host_unit_leaves_the_agents_in_tmux() {
        let mut f = fresh(Os::Linux);
        f.herdr = false;
        let s = start(&f);
        // The host starts the tmux server: under systemd's default it would end with the unit.
        assert!(s.host.text.contains("\nKillMode=process\n"));
        assert!(!s.hub.text.contains("KillMode"));
    }

    #[test]
    fn only_the_apps_own_unchanged_copy_is_replaced_and_only_by_a_newer_one() {
        let old = "agent-fleet 0.1.0 aaaa\n";
        for carried in ["agent-fleet 0.2.0 bbbb", "agent-fleet 0.1.10"] {
            assert_eq!(follow(false, false, old, old, carried), Follow::Replace);
        }
        for carried in ["agent-fleet 0.1.0 bbbb", "agent-fleet 0.0.9", "something"] {
            assert_eq!(
                follow(false, false, old, old, carried),
                Follow::Leave,
                "{carried}"
            );
        }
        // Someone else put another one there since.
        let theirs = "agent-fleet 0.1.0 cccc\n";
        assert_eq!(
            follow(false, false, old, theirs, "agent-fleet 0.2.0"),
            Follow::Leave
        );
    }

    #[test]
    fn a_package_upgrade_restarts_the_services_that_run_its_binary() {
        let (old, new) = ("agent-fleet 0.1.0 aaaa", "agent-fleet 0.2.0 bbbb");
        assert_eq!(follow(true, false, old, new, new), Follow::Restart);
        assert_eq!(follow(true, false, old, old, old), Follow::Leave);
    }

    #[test]
    fn a_restart_that_did_not_happen_is_tried_again() {
        let (old, new) = ("agent-fleet 0.1.0 aaaa", "agent-fleet 0.2.0 bbbb");
        // Replaced and noted so, the restart failed.
        assert_eq!(follow(false, true, new, new, new), Follow::Restart);
        assert_eq!(follow(false, false, new, new, new), Follow::Leave);
        // Cut off between the replacement and its note.
        assert_eq!(follow(false, false, old, new, new), Follow::Restart);
        // The app was updated once more meanwhile.
        let newer = "agent-fleet 0.3.0 cccc";
        assert_eq!(follow(false, true, new, new, newer), Follow::Replace);
        // Someone else's binary since: left, pending or not.
        assert_eq!(follow(false, true, new, old, newer), Follow::Leave);
    }

    #[test]
    fn what_the_app_starts_does_not_see_the_appimage() {
        let clean = |v| outside("/tmp/a", v);
        assert_eq!(
            clean("/tmp/a/usr/bin/:/usr/bin:/bin"),
            Some(Some("/usr/bin:/bin".into()))
        );
        for only_its_own in ["/tmp/a", "/tmp/a/usr/", "/tmp/a/usr/lib/gstreamer:"] {
            assert_eq!(clean(only_its_own), Some(None), "{only_its_own}");
        }
        for theirs in ["/usr/bin:/bin", "/tmp/ab/bin", ""] {
            assert_eq!(clean(theirs), None, "{theirs}");
        }
    }

    #[test]
    fn the_app_has_the_fleets_version() {
        // One release carries both, under one tag.
        let fleet = include_str!("../../Cargo.toml");
        let line = format!("\nversion = \"{}\"\n", env!("CARGO_PKG_VERSION"));
        assert!(
            fleet.contains(&line),
            "set desktop/Cargo.toml to the fleet's version"
        );
    }

    #[test]
    fn a_plist_is_escaped_and_restarts_only_after_a_failure() {
        let mut f = fresh(Os::Mac);
        f.path = "/a&b:/usr/bin".into();
        let s = start(&f);
        assert_eq!(
            s.host.file,
            Path::new("/h/Library/LaunchAgents/agent-fleet.host.plist")
        );
        assert!(s.host.text.contains("<string>agent-fleet.host</string>"));
        assert!(s.host.text.contains("/a&amp;b:/usr/bin"));
        assert!(
            s.host
                .text
                .contains("<key>SuccessfulExit</key>\n    <false/>")
        );
    }
}
