//! `setup --service` (#1901): the hub, the host and, with tmux, its server as systemd user
//! services. What was made is in the run's record, and `--remove` takes away only that. herdr's
//! server is not one yet: it resumes agents by itself, without the fleet's settings (#2215).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use super::run::{self, Wrote};
use super::{Line, fix, fyi, good, note};
use crate::{kill, platform, service_unit, setup};

const LIMIT: Duration = Duration::from_secs(60);

/// Said with every yes to services: what keeps them all down, and what brings them back.
pub(super) const MANAGER_ENDS: &str = "The services run under your user's service manager. If it \
     ends (memory running out can end it), they all stay down until you run `sudo systemctl start \
     user@$(id -u)` or restart the computer.";

/// The services, in the order `--remove` takes them: the host reports its end to the hub, and
/// tmux's end takes its panes.
const ROLES: [&str; 3] = ["host", "hub", "tmux"];

/// `text` as one word of a unit file. `exec`: in a command line `$` is a variable's start.
fn word(text: &str, exec: bool) -> Result<String> {
    if text.chars().any(char::is_control) {
        bail!("{text:?} has a control character: it cannot go in a unit file");
    }
    let text = text
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    let text = if exec { text.replace('$', "$$") } else { text };
    Ok(format!("\"{text}\""))
}

/// What one unit runs.
pub(super) struct Unit<'a> {
    pub role: &'a str,
    pub command: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// The unit file. A fault starts it again after a pause, five times in five minutes and no more.
/// `OOMPolicy=continue`: one process ended for memory ends no other of the unit.
pub(super) fn text(instance: &str, u: &Unit) -> Result<String> {
    let words = |args: &[String]| -> Result<String> {
        let words: Result<Vec<String>> = args.iter().map(|a| word(a, true)).collect();
        Ok(words?.join(" "))
    };
    let mut after = String::new();
    if u.role == "host" {
        // tmux's is not there on a herdr fleet, where the line says nothing.
        let (hub, tmux) = (
            service_unit::name(instance, "hub"),
            service_unit::name(instance, "tmux"),
        );
        after = format!("After={hub} {tmux}\nWants={tmux}\n");
    }
    let mut service = format!("ExecStart={}\n", words(&u.command)?);
    for (key, value) in &u.env {
        service += &format!("Environment={}\n", word(&format!("{key}={value}"), false)?);
    }
    match u.role {
        // A host that started a server, or an agent's program, does not end it on its own stop.
        "host" => service += "KillMode=process\n",
        // Started means answering: the host must not start a server of its own meanwhile.
        "tmux" => {
            let ready = "i=0; until \"$0\" \"$1\" \"$2\" list-sessions >/dev/null 2>&1; do \
                         i=$((i+1)); [ $i -lt 100 ] || exit 1; sleep 0.1; done";
            let mut post: Vec<String> = vec!["/bin/sh".into(), "-c".into(), ready.into()];
            post.extend(u.command.iter().take(3).cloned());
            // Not started beside a server that answers: skipped, which is no failure, and the
            // host starts it once that server is gone.
            let none = "! \"$0\" \"$1\" \"$2\" list-sessions >/dev/null 2>&1";
            let mut check: Vec<String> = vec!["/bin/sh".into(), "-c".into(), none.into()];
            check.extend(u.command.iter().take(3).cloned());
            service += &format!("ExecCondition={}\n", words(&check)?);
            service += &format!("ExecStartPost={}\n", words(&post)?);
            // Not the home folder, where a unit starts: every pane would keep it busy.
            service += "WorkingDirectory=/\n";
        }
        _ => {}
    }
    Ok(format!(
        "{mark}\n[Unit]\nDescription=agent-fleet {role}\n\
         {after}StartLimitIntervalSec=300\nStartLimitBurst=5\n\n[Service]\n{service}\
         Restart=on-failure\nRestartSec=5\nOOMPolicy=continue\n\n[Install]\n\
         WantedBy=default.target\n",
        role = u.role,
        mark = service_unit::MARK,
    ))
}

fn systemctl(args: &[&str]) -> Result<()> {
    let mut c = Command::new("systemctl");
    c.arg("--user").args(args);
    let out = kill::limited_sync(c, LIMIT).context("systemctl --user")?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        bail!("systemctl --user {}: {}", args.join(" "), why.trim());
    }
    Ok(())
}

/// Writes `u`'s unit and starts it, now and with the computer. It is on record before it starts,
/// so `--remove` finds it whatever happens next. A file `setup` did not write is never written
/// over, and one changed since is left as it is.
pub(super) fn start(data_dir: &Path, instance: &str, u: &Unit) -> Result<()> {
    let name = service_unit::name(instance, u.role);
    let file = service_unit::dir()?.join(&name);
    let recorded = run::services(data_dir)?.units;
    let ours = recorded.iter().find(|w| w.file == file);
    let there = file.exists();
    if there && ours.is_none() {
        bail!(
            "{} is there and setup did not write it: it is left as it is",
            file.display()
        );
    }
    if !there || ours.is_some_and(Wrote::unchanged) {
        let dir = file.parent().context("no folder")?;
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        std::fs::write(&file, text(instance, u)?)
            .with_context(|| format!("write {}", file.display()))?;
        let wrote = Wrote::of(&file)?;
        run::change_services(data_dir, |s| {
            s.units.retain(|w| w.file != file);
            s.units.push(wrote);
        })?;
    }
    systemctl(&["daemon-reload"])?;
    // One that gave up after repeated faults starts again only after this.
    let _ = systemctl(&["reset-failed", &name]);
    systemctl(&["enable", "--now", &name])
}

/// A line for each of `instance`'s services that stopped after repeated faults.
pub(super) fn failed(instance: &str) -> Vec<Line> {
    let Ok(dir) = service_unit::dir() else {
        return Vec::new();
    };
    ROLES
        .iter()
        .map(|role| service_unit::name(instance, role))
        .filter(|name| dir.join(name).is_file() && systemctl(&["is-failed", "-q", name]).is_ok())
        .map(|name| {
            fix(format!(
                "the service {name} stopped after repeated faults: `journalctl --user -u {name}` \
                 says why; then run `systemctl --user reset-failed {name}` and `systemctl --user \
                 start {name}`"
            ))
        })
        .collect()
}

/// Whether tmux's service holds a window, which would end with it.
#[derive(Debug, PartialEq)]
enum Windows {
    Some,
    None,
    /// Why it cannot be told. The service stays.
    NotKnown(String),
}

/// The words of a unit's line, as [`word`] wrote them.
fn words(line: &str, exec: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = line.chars();
    while chars.by_ref().any(|c| c == '"') {
        let mut word = String::new();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => word.extend(chars.next()),
                c => word.push(c),
            }
        }
        let word = word.replace("%%", "%");
        out.push(if exec { word.replace("$$", "$") } else { word });
    }
    out
}

/// Asks the server the unit runs, with the program and the `TMUX_TMPDIR` written in it: this
/// shell's may be others, and would find no server. `active`: what `systemctl` says of the unit.
fn windows(active: &str, unit: &str) -> Windows {
    match active {
        "inactive" | "failed" => return Windows::None,
        "active" => {}
        other => return Windows::NotKnown(format!("systemd says it is {other:?}")),
    }
    let lines = |key: &'static str| unit.lines().filter_map(move |l| l.strip_prefix(key));
    let exec = lines("ExecStart=")
        .flat_map(|l| words(l, true))
        .collect::<Vec<_>>();
    let [program, flag, label, ..] = &exec[..] else {
        return Windows::NotKnown("its unit names no tmux server".into());
    };
    let mut c = Command::new(program);
    c.env_remove("TMUX").env_remove("TMUX_TMPDIR");
    let env = lines("Environment=").flat_map(|l| words(l, false));
    if let Some(dir) = env
        .filter_map(|v| v.strip_prefix("TMUX_TMPDIR=").map(str::to_string))
        .next_back()
    {
        c.env("TMUX_TMPDIR", dir);
    }
    // Not `list-panes -a`: an empty server answers it with an error ("no current target").
    c.args(["-u", flag, label, "list-sessions"]);
    match kill::limited_sync(c, LIMIT) {
        Ok(o) if o.status.success() && o.stdout.is_empty() => Windows::None,
        Ok(o) if o.status.success() => Windows::Some,
        Ok(o) => Windows::NotKnown(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => Windows::NotKnown(format!("{e:#}")),
    }
}

/// What `systemctl` says of `name`: `active`, `inactive`, `failed`, …; empty when it says nothing.
fn active(name: &str) -> String {
    let mut c = Command::new("systemctl");
    c.args(["--user", "is-active", name]);
    kill::limited_sync(c, LIMIT)
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Why tmux's service `name` stays, if it does.
fn kept(name: &str, file: &Path) -> Option<String> {
    let unit = std::fs::read_to_string(file).unwrap_or_default();
    match windows(&active(name), &unit) {
        Windows::None => None,
        Windows::Some => Some(
            "tmux still has windows, which would end with it; close them and run this again".into(),
        ),
        Windows::NotKnown(why) => Some(format!(
            "whether tmux has windows is not known ({why}); when none are left, run `systemctl \
             --user disable --now {name}`"
        )),
    }
}

/// Takes away the services on record that are still as `setup` wrote them; says what stays.
pub(super) fn remove(data_dir: &Path, instance: &str, say: impl Fn(Line)) -> Result<()> {
    let made = run::services(data_dir)?;
    let mut gone = Vec::new();
    for role in ROLES {
        let name = service_unit::name(instance, role);
        let named = |w: &&Wrote| w.file.file_name().is_some_and(|f| f == name.as_str());
        let Some(wrote) = made.units.iter().find(named) else {
            continue;
        };
        if !wrote.file.exists() {
            gone.push(wrote.file.clone());
        } else if !wrote.unchanged() {
            say(note(format!(
                "left {}: it was changed since setup wrote it",
                wrote.file.display()
            )));
        } else if let Some(why) = (role == "tmux").then(|| kept(&name, &wrote.file)).flatten() {
            say(note(format!("left the service {name}: {why}")));
        } else {
            systemctl(&["disable", "--now", &name])?;
            std::fs::remove_file(&wrote.file)
                .with_context(|| format!("delete {}", wrote.file.display()))?;
            say(good(format!("removed the service {name}")));
            gone.push(wrote.file.clone());
        }
    }
    if !gone.is_empty() {
        systemctl(&["daemon-reload"])?;
        run::change_services(data_dir, |s| s.units.retain(|w| !gone.contains(&w.file)))?;
    }
    if made.linger {
        say(fyi(format!(
            "your services still start with the computer (other ones may need that): `loginctl \
             disable-linger {}` turns it off",
            user()
        )));
    }
    Ok(())
}

fn user() -> String {
    std::env::var("USER").unwrap_or_else(|_| "$USER".into())
}

fn loginctl(args: &[&str]) -> Option<std::process::Output> {
    let mut c = Command::new("loginctl");
    c.arg("--no-ask-password").args(args);
    kill::limited_sync(c, LIMIT).ok()
}

/// Whether this user's services start with the computer now; `None` when the computer gives no
/// answer, which is neither.
pub(super) fn lingers() -> Option<bool> {
    loginctl(&["show-user", &user(), "-p", "Linger", "--value"])
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "yes")
}

/// Has this user's services start with the computer. `false`: the computer refused, and the line
/// says what a person types.
pub(super) fn linger(data_dir: &Path, say: impl Fn(Line)) -> Result<bool> {
    let was = lingers();
    if was == Some(true) {
        return Ok(true);
    }
    let user = user();
    // On record before it is done, so that the way back knows whose it is. Only when the
    // computer said it was off: what may have been on already is never turned off.
    if was == Some(false) {
        run::change_services(data_dir, |s| s.linger = true)?;
    }
    if loginctl(&["enable-linger", &user]).is_some_and(|o| o.status.success()) {
        say(good("your services start with the computer"));
        return Ok(true);
    }
    if was == Some(false) {
        run::change_services(data_dir, |s| s.linger = false)?;
    }
    say(note(format!(
        "the services start only when you sign in: run `sudo loginctl enable-linger {user}` to \
         have them start with the computer"
    )));
    Ok(false)
}

/// Turns lingering off again, when the record says this setup turned it on. Never while tmux's
/// server runs in its unit: it is in the user's service manager then, which without lingering
/// ends at the last sign-out, and every agent with it.
pub(super) fn unlinger(data_dir: &Path, instance: &str, say: impl Fn(Line)) -> Result<()> {
    if !run::services(data_dir)?.linger {
        return Ok(());
    }
    let user = user();
    if let Some(line) = holds_lingering(instance) {
        say(note(line));
        return Ok(());
    }
    if loginctl(&["disable-linger", &user]).is_some_and(|o| o.status.success()) {
        run::change_services(data_dir, |s| s.linger = false)?;
    } else {
        say(note(format!(
            "lingering stays on: `sudo loginctl disable-linger {user}` turns it off"
        )));
    }
    Ok(())
}

/// Whether taking tmux's service away ends the server `pid`: its unit is on record and runs it.
/// systemd still names the server of a unit whose file is gone, and nothing stops that one.
pub(super) fn stop_ends(data_dir: &Path, instance: &str, pid: u32) -> Result<bool> {
    let name = service_unit::name(instance, "tmux");
    let made = run::services(data_dir)?;
    let on_record = |w: &Wrote| w.file.file_name().is_some_and(|f| f == name.as_str());
    Ok(made.units.iter().any(on_record) && main_pid(&name)? == Some(pid))
}

/// Why lingering has to stay, if it does. systemd keeps a running unit whose file is gone.
pub(super) fn holds_lingering(instance: &str) -> Option<String> {
    let server = main_pid(&service_unit::name(instance, "tmux"));
    lingering_stays(server, &user())
}

/// Only systemd saying that no server runs lets lingering be turned off.
fn lingering_stays(server: Result<Option<u32>>, user: &str) -> Option<String> {
    let why = match server {
        Ok(None) => return None,
        Ok(Some(_)) => "tmux's server, with your agents, runs in your service manager".to_string(),
        Err(e) => format!("whether tmux's server runs in your service manager is not known ({e})"),
    };
    Some(format!(
        "lingering stays on: {why}, which would end with your last sign-out. Once your agents have \
         ended: `loginctl disable-linger {user}`"
    ))
}

/// The process systemd runs for `name` now; `None` when it says that none runs. No answer is an
/// error, never that.
pub(super) fn main_pid(name: &str) -> Result<Option<u32>> {
    let mut c = Command::new("systemctl");
    c.args(["--user", "show", "-p", "MainPID", "--value", name]);
    let out = kill::limited_sync(c, LIMIT).ok();
    let out = out
        .as_ref()
        .map(|o| (o.status.success(), o.stdout.as_slice()));
    pid_in(name, out)
}

/// [`main_pid`] of what `systemctl` answered: whether it succeeded, and what it printed.
fn pid_in(name: &str, answer: Option<(bool, &[u8])>) -> Result<Option<u32>> {
    let pid = answer
        .filter(|(ok, _)| *ok)
        .and_then(|(_, out)| String::from_utf8_lossy(out).trim().parse::<u32>().ok());
    let Some(pid) = pid else {
        bail!("systemctl did not say which process {name} runs");
    };
    Ok((pid != 0).then_some(pid))
}

/// What the service manager gives every service, beside what its unit names.
pub(super) fn manager_env() -> Vec<(String, String)> {
    let mut c = Command::new("systemctl");
    c.args(["--user", "show-environment"]);
    let out = kill::limited_sync(c, LIMIT).map(|o| o.stdout);
    String::from_utf8_lossy(&out.unwrap_or_default())
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Takes `role`'s unit away on the way back into panes. The hub's and the host's services end
/// with it; tmux's server is left running, and only its unit goes.
pub(super) fn retire(data_dir: &Path, instance: &str, role: &str) -> Result<()> {
    let name = service_unit::name(instance, role);
    let recorded = run::services(data_dir)?.units;
    let named = |w: &&Wrote| w.file.file_name().is_some_and(|f| f == name.as_str());
    let Some(wrote) = recorded.iter().find(named) else {
        return Ok(());
    };
    let file = wrote.file.clone();
    if file.exists() {
        if !wrote.unchanged() {
            let now = if role == "tmux" { "" } else { " --now" };
            bail!(
                "{} was changed since setup wrote it, so it is left as it is, and {name} still \
                 runs as before: keep a copy of your change, then `systemctl --user disable{now} {name}`, \
                 delete the file, run `systemctl --user daemon-reload` and `agent-fleet setup` again",
                file.display()
            );
        }
        // `--now` ends what the unit runs: the hub and the host, never tmux's server.
        let now = (role != "tmux").then_some("--now");
        let args: Vec<&str> = ["disable"].into_iter().chain(now).chain([&*name]).collect();
        systemctl(&args)?;
        std::fs::remove_file(&file).with_context(|| format!("delete {}", file.display()))?;
        systemctl(&["daemon-reload"])?;
    }
    run::change_services(data_dir, |s| s.units.retain(|w| w.file != file))
}

/// The folders of `path` that are there and are not temporary, each once.
fn lasting(path: &str, temporary: &[PathBuf]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for dir in path.split(':') {
        let p = Path::new(dir);
        let temp = temporary.iter().any(|t| p.starts_with(t));
        if p.is_absolute() && p.is_dir() && !temp && !out.iter().any(|d| d == dir) {
            out.push(dir.into());
        }
    }
    out
}

fn temporary() -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = ["/tmp", "/var/tmp", "/dev/shm", "/run/user"]
        .map(PathBuf::from)
        .into();
    all.extend(std::env::var_os("TMPDIR").map(PathBuf::from));
    all
}

/// Whether `file` is in a folder that may be gone after a restart.
pub(super) fn is_temporary(file: &Path) -> bool {
    temporary().iter().any(|t| file.starts_with(t))
}

/// The `TMUX_TMPDIR` that tmux's and the host's units need to find the server `setup` sees;
/// `None` where tmux's own `/tmp` does. `Err`: one that may be gone after a restart.
pub(super) fn tmux_dir(set: Option<std::ffi::OsString>) -> Result<Option<String>, PathBuf> {
    let Some(dir) = set.filter(|d| !d.is_empty()).map(PathBuf::from) else {
        return Ok(None);
    };
    match dir.as_path() {
        d if d == Path::new("/tmp") => Ok(None),
        d if is_temporary(d) => Err(dir),
        d => Ok(Some(d.to_string_lossy().into_owned())),
    }
}

/// `tmux -V`'s answer when that tmux has no `-D`, which came with 3.2. A version that cannot be
/// read is let through: tmux then says it itself.
pub(super) fn tmux_too_old() -> Option<String> {
    let mut c = Command::new("tmux");
    c.arg("-V");
    let out = kill::limited_sync(c, LIMIT).ok()?;
    let said = String::from_utf8_lossy(&out.stdout).trim().to_string();
    before_3_2(&said).then_some(said)
}

fn before_3_2(said: &str) -> bool {
    let number = said.split_whitespace().last().unwrap_or_default();
    let number = number.strip_prefix("next-").unwrap_or(number);
    let mut parts = number.split(|c: char| !c.is_ascii_digit());
    let mut part = || parts.next().and_then(|p| p.parse::<u32>().ok());
    matches!((part(), part()), (Some(major), Some(minor)) if (major, minor) < (3, 2))
}

const MARK: &str = "__agent_fleet_path__";

/// The `PATH` of the person's login shell, asked with nothing of the caller's own: `setup` is
/// mostly run by an agent, whose `PATH` has folders of its own. `false`: the shell gave no answer
/// and this is a fixed list.
pub(super) fn login_path() -> (String, bool) {
    let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
    // `setsid`: an interactive shell with a terminal it is not the foreground of would stop.
    let mut c = Command::new("setsid");
    c.args(["-w", "timeout", "-s", "KILL", "5"])
        .arg(&shell)
        .args([
            "-l",
            "-i",
            "-c",
            &format!("printf '\\n{MARK}%s\\n' \"$PATH\""),
        ])
        .env_clear()
        .env("SHELL", &shell)
        .env("TERM", "dumb");
    for key in ["HOME", "USER", "LOGNAME", "LANG"] {
        if let Some(v) = std::env::var_os(key) {
            c.env(key, v);
        }
    }
    let said = kill::limited_sync(c, Duration::from_secs(10)).ok();
    let said = said.map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    let asked = said
        .iter()
        .flat_map(|s| s.lines())
        .filter_map(|l| l.strip_prefix(MARK))
        .next_back()
        .map(|p| lasting(p, &temporary()))
        .filter(|dirs| !dirs.is_empty());
    if let Some(dirs) = asked {
        return (dirs.join(":"), true);
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let fixed = format!(
        "/home/linuxbrew/.linuxbrew/bin:{home}/.local/bin:/usr/local/bin:/usr/bin:/bin:\
         /usr/local/sbin:/usr/sbin:/sbin"
    );
    (lasting(&fixed, &temporary()).join(":"), false)
}

/// `name` on the services' `PATH`, by the path that stays across an upgrade: the link a package
/// manager keeps there, never what it points at.
pub(super) fn program(path: &str, name: &str) -> Result<String> {
    let found = setup::on(path.as_ref(), name)
        .with_context(|| format!("{name} is not on your login shell's PATH"))?;
    Ok(found.to_string_lossy().into_owned())
}

/// Whether this machine can have them: the platform's answer, and then whether this user's
/// manager answers.
pub(super) fn here() -> platform::UserServices {
    use platform::UserServices;
    match platform::user_services() {
        UserServices::Here if systemctl(&["show-environment"]).is_err() => UserServices::NoManager,
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::DEFAULT_INSTANCE;

    #[test]
    fn no_answer_of_systemctl_is_not_that_nothing_runs() {
        assert_eq!(pid_in("u", Some((true, b"0\n"))).unwrap(), None);
        assert_eq!(pid_in("u", Some((true, b"41\n"))).unwrap(), Some(41));
        for answer in [None, Some((false, b"0\n".as_slice())), Some((true, b""))] {
            assert!(pid_in("u", answer).is_err(), "{answer:?}");
        }
        assert!(lingering_stays(pid_in("u", None), "a").is_some());
        assert!(lingering_stays(Ok(Some(41)), "a").is_some());
        assert!(lingering_stays(Ok(None), "a").is_none());
    }

    fn of(role: &'static str, command: &[&str]) -> String {
        let u = Unit {
            role,
            command: command.iter().map(|s| s.to_string()).collect(),
            env: vec![("PATH".into(), "/a b:/$x%".into())],
        };
        text("tea", &u).unwrap()
    }

    #[test]
    fn each_unit_stops_starting_again_and_survives_one_process_ended_for_memory() {
        for role in ["hub", "host", "tmux"] {
            let t = of(role, &["/bin/x", "-L", "s", "-D"]);
            for line in [
                "StartLimitIntervalSec=300",
                "StartLimitBurst=5",
                "Restart=on-failure",
                "RestartSec=5",
                "OOMPolicy=continue",
                "Environment=\"PATH=/a b:/$x%%\"",
            ] {
                assert!(t.lines().any(|l| l == line), "{role}: no {line} in\n{t}");
            }
        }
    }

    #[test]
    fn the_host_keeps_what_it_started_and_tmux_is_up_once_it_answers() {
        let host = of("host", &["/bin/x", "host"]);
        assert!(host.contains("\nKillMode=process\n"), "{host}");
        assert!(
            host.contains("\nWants=agent-fleet-tea-tmux.service\n"),
            "{host}"
        );
        let tmux = of("tmux", &["/bin/tmux", "-L", "s", "-D"]);
        assert!(!tmux.contains("KillMode"), "{tmux}");
        assert!(tmux.contains("\nWorkingDirectory=/\n"), "{tmux}");
        let post = tmux
            .lines()
            .find(|l| l.starts_with("ExecStartPost="))
            .unwrap();
        assert!(post.contains("until \\\"$$0\\\""), "{post}");
        assert!(post.ends_with("\"/bin/tmux\" \"-L\" \"s\""), "{post}");
        let check = tmux
            .lines()
            .find(|l| l.starts_with("ExecCondition="))
            .unwrap();
        assert!(check.contains("! \\\"$$0\\\""), "{check}");
        assert!(check.ends_with("\"/bin/tmux\" \"-L\" \"s\""), "{check}");
        assert!(!host.contains("ExecCondition="), "{host}");
        assert_eq!(service_unit::role_name(DEFAULT_INSTANCE, "hub"), "hub");
    }

    #[test]
    fn a_lasting_tmux_dir_goes_into_the_units_and_a_temporary_one_is_refused() {
        let set = |v: &str| tmux_dir(Some(v.into()));
        assert_eq!(tmux_dir(None), Ok(None));
        assert_eq!(set(""), Ok(None));
        assert_eq!(set("/tmp"), Ok(None));
        assert_eq!(set("/srv/tmux"), Ok(Some("/srv/tmux".into())));
        assert_eq!(set("/tmp/x"), Err("/tmp/x".into()));
        assert_eq!(set("/run/user/1000"), Err("/run/user/1000".into()));
    }

    #[test]
    fn a_tmux_that_does_not_answer_is_not_one_without_windows() {
        let d = tempfile::tempdir().unwrap();
        let tmux = d.path().join("tmux");
        // Answers only for the folder in its unit, as a server does.
        crate::write_script(
            &tmux,
            "#!/bin/sh\n[ \"$TMUX_TMPDIR\" = /srv/%$ ] || { echo no server >&2; exit 1; }\n\
             echo %1\n",
        );
        let unit = |env: &str| {
            let u = Unit {
                role: "tmux",
                command: vec![tmux.to_str().unwrap().into(), "-L".into(), "s".into()],
                env: vec![("TMUX_TMPDIR".into(), env.into())],
            };
            text("default", &u).unwrap()
        };
        assert_eq!(windows("active", &unit("/srv/%$")), Windows::Some);
        let other = windows("active", &unit("/srv/other"));
        assert_eq!(other, Windows::NotKnown("no server".into()));
        for unsaid in ["", "activating"] {
            assert!(matches!(
                windows(unsaid, &unit("/srv/%$")),
                Windows::NotKnown(_)
            ));
        }
        assert_eq!(windows("inactive", &unit("/srv/other")), Windows::None);
        std::fs::remove_file(&tmux).unwrap();
        assert!(matches!(
            windows("active", &unit("/srv/%$")),
            Windows::NotKnown(_)
        ));
    }

    #[test]
    fn only_a_tmux_before_3_2_is_too_old() {
        for old in ["tmux 2.9a", "tmux 3.0", "tmux 3.1c"] {
            assert!(before_3_2(old), "{old}");
        }
        for fine in [
            "tmux 3.2",
            "tmux 3.6",
            "tmux next-3.4",
            "tmux openbsd-7.5",
            "",
        ] {
            assert!(!before_3_2(fine), "{fine}");
        }
    }

    #[test]
    fn temporary_and_missing_folders_are_no_part_of_a_services_path() {
        let d = tempfile::tempdir().unwrap();
        let keep = d.path().join("keep");
        let scratch = d.path().join("scratch");
        std::fs::create_dir_all(&keep).unwrap();
        std::fs::create_dir_all(scratch.join("bin")).unwrap();
        let (k, s) = (keep.display(), scratch.join("bin"));
        let path = format!("{k}:{}:{k}:/no/such/dir:relative", s.display());
        assert_eq!(lasting(&path, &[scratch]), [k.to_string()]);
    }
}
