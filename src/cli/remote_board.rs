//! `agent-fleet ui` on a machine its person reached over ssh (#1692). `$BROWSER` still opens the
//! page: an editor's Remote SSH sets it to a helper that opens it on the person's computer, with
//! the port forwarded. Without one, or when it fails, no browser opens there: `ui` prints the
//! `ssh -N -L` line to run on that computer and the board's address. The same on a Linux server
//! with no screen and no `SSH_CONNECTION` (herdr run as a service).

use super::ctx::{Ctx, open_address, open_board, read_token, sign_in_code, signed_in_address};
use crate::client::{DEFAULT_INSTANCE, Refused};
use crate::event::Level;
use crate::mux::T3Ledger;
use crate::state::State;
use anyhow::{Context, Result, bail};
use std::net::IpAddr;

/// What `init`, the README and the GUIDE tell a person whose hub is on a server.
pub(crate) const STEPS: &str = "\
- With Cursor or VS Code: open the server over its Remote SSH and run `agent-fleet ui` in the
  editor's terminal. The board opens in your computer's browser.
- With plain ssh: run `agent-fleet ui` on the server. Run the `ssh -N` line it prints on your own
  computer, leave it open, and open the address it prints in that computer's browser.";

/// The `SSH_CONNECTION` of the person at this terminal; `None` on their own machine. A tmux
/// pane keeps the environment it was born with, so inside tmux the session's value, renewed at
/// each attach, comes first.
pub(crate) fn ssh_connection() -> Option<String> {
    let tmux = std::env::var_os("TMUX").and_then(|_| {
        let out = std::process::Command::new("tmux")
            .args(["-u", "show-environment", "SSH_CONNECTION"])
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    });
    current(std::env::var("SSH_CONNECTION").ok(), tmux.as_deref())
}

/// `tmux` is `show-environment`'s line: `NAME=value`, or `-NAME` once a client without one
/// attached. Without an answer the process's own value stands.
fn current(env: Option<String>, tmux: Option<&str>) -> Option<String> {
    let value = match tmux.map(str::trim) {
        Some("-SSH_CONNECTION") => None,
        Some(line) => line
            .strip_prefix("SSH_CONNECTION=")
            .map(str::to_string)
            .or(env),
        None => env,
    };
    value.filter(|v| !v.trim().is_empty())
}

/// Whether a person reads this output. The signed-in address carries the operator token, which
/// must not land in an agent's chat or log: an agent's command has a pipe, and one that asks for
/// a terminal still runs under an agent's process. A process table that cannot be read proves
/// nothing.
pub(crate) fn person_reads() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal() && !agent_runs_this()
}

/// Whether an agent of the fleet, or one like it, runs this command; also when that cannot be
/// read. An agent that clears its environment and leaves its process tree passes.
pub(crate) fn agent_runs_this() -> bool {
    std::env::var_os("CLAUDECODE").is_some_and(|v| !v.is_empty())
        || !crate::kill::table()
            .is_ok_and(|t| crate::kill::agent_of(&t, std::process::id()).is_none())
}

/// The server's address as `ssh` takes it, when the person's computer can use it: not one of
/// this machine only, and not a private one reached from a public one (NAT).
fn reachable(client: &str, server: &str) -> Option<String> {
    let ip = |s: &str| s.parse::<IpAddr>().ok().map(|a| a.to_canonical());
    let (client, server) = (ip(client)?, ip(server)?);
    let local_only = |a: IpAddr| match a {
        IpAddr::V4(a) => a.is_loopback() || a.is_link_local() || a.is_unspecified(),
        IpAddr::V6(a) => a.is_loopback() || a.is_unicast_link_local() || a.is_unspecified(),
    };
    let private = |a: IpAddr| match a {
        IpAddr::V4(a) => a.is_private(),
        IpAddr::V6(a) => a.is_unique_local(),
    };
    let behind_nat = private(server) && !private(client);
    (!local_only(server) && !behind_nat).then(|| server.to_string())
}

/// Whether a page opened here reaches the person: not over ssh, and this machine has a screen.
pub(crate) fn screen_here() -> bool {
    screen(ssh_connection().as_deref())
}

fn screen(connection: Option<&str>) -> bool {
    let var = |name: &str| std::env::var(name).ok();
    connection.is_none() && !(cfg!(target_os = "linux") && headless(var))
}

/// `text` with every command in it naming the fleet `instance`: typed as printed, one without the
/// name acts on another fleet (#2180). The default fleet's commands stay as they are.
pub(crate) fn in_fleet(text: &str, instance: &str) -> String {
    if instance == DEFAULT_INSTANCE {
        return text.to_string();
    }
    // What stands before a command in the texts; prose says "the agent-fleet repository".
    ["`", ": ", "; ", "TMUX "]
        .iter()
        .fold(text.to_string(), |out, before| {
            let named = format!("{before}agent-fleet --instance {instance} ");
            // A command that names a fleet already keeps that name alone.
            out.replace(&format!("{before}agent-fleet "), &named)
                .replace(
                    &format!("{named}--instance "),
                    &format!("{before}agent-fleet --instance "),
                )
        })
}

/// `ui` without `--url` or `--text`.
pub(crate) async fn show(ctx: &Ctx, hub: &str) -> Result<()> {
    let connection = ssh_connection();
    let var = |name: &str| std::env::var(name).ok();
    if screen(connection.as_deref()) {
        return open_board(hub, &read_token(ctx)?, &ctx.cli.instance).await;
    }
    // Only an ssh session gets here with `$BROWSER` set.
    if var("BROWSER").is_some_and(|b| !b.trim().is_empty()) {
        // An editor's helper left over from a closed window fails: then the line below.
        // A hub that gives no address fails the command; only the opener may be passed over.
        let address = signed_in_address(hub, &read_token(ctx)?, &ctx.cli.instance).await?;
        match open_address(hub, &address) {
            Ok(()) => return Ok(()),
            Err(_) => println!("$BROWSER could not open the board.\n"),
        }
    }
    let token = if person_reads() {
        Some(read_token(ctx)?)
    } else {
        None
    };
    let user = std::env::var("USER").or_else(|_| std::env::var("LOGNAME"));
    let user = user.ok();
    let text = instructions(
        connection.as_deref(),
        user.as_deref(),
        hub,
        token.as_deref(),
    );
    print!("{}", in_fleet(&text, &ctx.cli.instance));
    Ok(())
}

/// `ui --link`: an address that signs a browser in once, which may be shown in a chat.
/// Refused for a fleet agent that is not the coordinator: a guard against accidents, not a
/// boundary, for whoever holds the shared token can ask the hub itself.
pub(crate) async fn link(ctx: &Ctx, hub: &str) -> Result<()> {
    if fleet_agent_here(ctx).await? {
        bail!(
            "--link prints an address that signs in as the operator, and only the coordinator or \
             a person's own chat may have it in its transcript: ask them"
        );
    }
    let code = sign_in_code(hub, &read_token(ctx)?, &ctx.cli.instance, false)
        .await?
        .context("this hub is older than sign-in links: update it")?;
    println!(
        "{hub}/#code={code}\n\nOpen it in a browser: it signs that browser in to the board. It works \
         once, for 10 minutes.\nWhoever opens it first is signed in: give it to nobody else."
    );
    Ok(())
}

/// Whether this command runs for an agent of the fleet that is not the coordinator. With no
/// `--as` or `AGENT_FLEET_AGENT` and outside herdr, it is no agent the fleet knows.
pub(crate) async fn fleet_agent_here(ctx: &Ctx) -> Result<bool> {
    // #2193: a taken chat is the fleet's, and a chat with a pane's mark is nobody, not a person.
    let dir = &ctx.paths.dir;
    if crate::seat::marked()
        || matches!(crate::mux::taken::chat_here(dir, crate::seat::var),
            crate::mux::taken::Shell::Chat(c) if c.name != crate::seat::COORDINATOR)
    {
        return Ok(true);
    }
    // T3 Code gives an agent no identity in its environment, only its thread.
    if let Some(thread) = crate::seat::var("T3CODE_THREAD_ID") {
        let ledger = T3Ledger::load(&ctx.paths.dir.join("t3code-ledger.json"))?;
        if let Some(name) = ledger.agent_in(&thread) {
            let state = ctx.state().await?;
            let root = state.coordinator().and_then(|id| id.rsplit('/').next());
            return Ok(root != Some(name.as_str()));
        }
    }
    if ctx.cli.me.is_none() && std::env::var_os("HERDR_ENV").is_none() {
        return Ok(false);
    }
    let me = ctx.me().await?.id;
    match ctx.state().await {
        Ok(state) => Ok(refused_a_link(&state, &me)),
        // A token the hub refuses gets no code either: asking for one says it in plain words.
        Err(e) if e.downcast_ref::<Refused>().is_some_and(|r| r.status == 401) => Ok(false),
        Err(e) => Err(e),
    }
}

/// An agent with a role or a spawn record is the fleet's; a person's own session has neither.
fn refused_a_link(state: &State, agent: &str) -> bool {
    match state.roles.get(agent) {
        Some(role) => role.level != Level::RootCoordinator,
        None => state.spawn_of(agent).is_some(),
    }
}

/// Nothing here can show a page: no display and no `$BROWSER`. WSL opens one on Windows.
fn headless(var: impl Fn(&str) -> Option<String>) -> bool {
    ["DISPLAY", "WAYLAND_DISPLAY", "BROWSER", "WSL_DISTRO_NAME"]
        .iter()
        .all(|name| var(name).is_none_or(|v| v.trim().is_empty()))
}

/// What `ui` prints instead of opening a page. `connection` is `SSH_CONNECTION`: client address
/// and port, then the server's; `None` on a server with no screen. With a `token` the address
/// signs the browser in.
pub(crate) fn instructions(
    connection: Option<&str>,
    user: Option<&str>,
    hub: &str,
    token: Option<&str>,
) -> String {
    let fields: Vec<&str> = connection.unwrap_or_default().split_whitespace().collect();
    let address = match fields[..] {
        [client, _, server, _] => reachable(client, server),
        _ => None,
    };
    let port = match fields[..] {
        [_, _, _, p] if p != "22" => format!("-p {p} "),
        _ => String::new(),
    };
    let target = reqwest::Url::parse(hub)
        .ok()
        .filter(|u| u.scheme() == "http")
        .and_then(|u| Some((u.host_str()?.to_string(), u.port_or_known_default()?)));
    let Some((hub_host, hub_port)) = target else {
        return format!("The board: {hub}/ (no ssh line for this address)\n");
    };
    let filled = address.is_some();
    let to = format!(
        "{}@{}",
        user.unwrap_or("<user>"),
        address.as_deref().unwrap_or("<the address you ssh to>")
    );
    // The local side names 127.0.0.1: without it a taken port leaves ssh listening on ::1 only,
    // and the address below would reach whatever holds the port, token and all.
    let line = format!(
        "ssh -N -o ExitOnForwardFailure=yes -L 127.0.0.1:{hub_port}:{hub_host}:{hub_port} {port}{to}"
    );
    let mut out = format!(
        "On your own computer, run this and leave it open:\n\n  {line}\n\n\
         Then open in your browser:\n\n  http://127.0.0.1:{hub_port}/"
    );
    match token {
        Some(t) => {
            out += &format!(
                "#token={t}\n\nThat address signs you in: do not share it or paste it into a chat.\n"
            )
        }
        None => {
            out += "\n\n`agent-fleet ui` typed in your own terminal on this machine prints it signed in.\n"
        }
    }
    if filled {
        out += "If you ssh to this machine another way (a jump host, a name in ~/.ssh/config), \
                use that in place of the last word.\n";
    }
    out += &format!(
        "Port {hub_port} taken on your computer? Change the first {hub_port} and the one in the address.\n"
    );
    if connection.is_some() {
        out += "At this machine's own screen? env -u SSH_CONNECTION -u TMUX agent-fleet ui\n";
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Role;

    const HUB: &str = "http://127.0.0.1:7710";

    fn line(connection: &str, hub: &str) -> String {
        instructions(Some(connection), Some("me"), hub, None)
            .lines()
            .find(|l| l.trim_start().starts_with("ssh -N"))
            .unwrap()
            .trim()
            .to_string()
    }

    #[test]
    fn a_link_is_the_coordinators_and_a_persons_but_no_other_agents() {
        let mut s = State::default();
        for (id, level) in [
            ("agent:h/s/root", Level::RootCoordinator),
            ("agent:h/s/lead", Level::DomainLead),
        ] {
            let role = Role {
                level,
                lead: None,
                domain: None,
                by: id.into(),
                since: chrono::Utc::now(),
            };
            s.roles.insert(id.into(), role);
        }
        assert!(!refused_a_link(&s, "agent:h/s/root"));
        assert!(refused_a_link(&s, "agent:h/s/lead"));
        assert!(!refused_a_link(&s, "agent:h/s/me"));
    }

    #[tokio::test]
    async fn a_hub_older_than_the_codes_gives_none() {
        let app = axum::Router::new();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hub = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        assert_eq!(
            sign_in_code(&hub, "t", "default", false).await.unwrap(),
            None
        );
    }

    #[test]
    fn the_line_carries_user_address_and_port() {
        let l = |c| line(c, HUB);
        let base = "ssh -N -o ExitOnForwardFailure=yes -L 127.0.0.1:7710:127.0.0.1:7710";
        assert_eq!(
            l("198.51.100.4 5000 203.0.113.7 22"),
            format!("{base} me@203.0.113.7")
        );
        assert_eq!(
            l("198.51.100.4 5000 203.0.113.7 2222"),
            format!("{base} -p 2222 me@203.0.113.7")
        );
        assert_eq!(
            l("::ffff:198.51.100.4 5000 ::ffff:203.0.113.7 22"),
            format!("{base} me@203.0.113.7")
        );
        // A LAN, or a VPN: both ends private.
        assert_eq!(
            l("192.168.1.9 5000 192.168.1.2 22"),
            format!("{base} me@192.168.1.2")
        );
        assert_eq!(
            line("198.51.100.4 5000 203.0.113.7 22", "http://[::1]:7799"),
            "ssh -N -o ExitOnForwardFailure=yes -L 127.0.0.1:7799:[::1]:7799 me@203.0.113.7"
        );
    }

    #[test]
    fn an_address_the_person_cannot_use_is_left_to_them() {
        for c in [
            "198.51.100.4 5000 10.0.0.5 22",
            "127.0.0.1 5000 127.0.0.1 22",
            "fe80::1%eth0 5000 fe80::2%eth0 22",
            "nonsense",
        ] {
            assert!(
                line(c, HUB).ends_with("me@<the address you ssh to>"),
                "{c}: {}",
                line(c, HUB)
            );
        }
    }

    #[test]
    fn only_a_given_token_is_printed_and_never_in_the_ssh_line() {
        let c = "198.51.100.4 5000 203.0.113.7 22";
        let person = instructions(Some(c), None, HUB, Some("s3cret"));
        assert!(person.contains("http://127.0.0.1:7710/#token=s3cret\n"));
        assert_eq!(person.matches("s3cret").count(), 1, "{person}");
        assert!(person.contains("<user>@203.0.113.7"), "{person}");
        let other = instructions(Some(c), None, HUB, None);
        assert!(other.contains("http://127.0.0.1:7710/\n"), "{other}");
        assert!(!other.contains("#token"), "{other}");
    }

    #[test]
    fn a_server_with_no_screen_gets_the_line_with_the_address_left_to_the_person() {
        assert!(headless(|_| None));
        assert!(headless(|_| Some(String::new())));
        for set in ["DISPLAY", "WAYLAND_DISPLAY", "BROWSER", "WSL_DISTRO_NAME"] {
            assert!(!headless(|n| (n == set).then(|| "x".into())), "{set}");
        }
        let out = instructions(None, Some("me"), HUB, None);
        assert!(out.contains("me@<the address you ssh to>\n"), "{out}");
        assert!(!out.contains("own screen"), "{out}");
    }

    #[test]
    fn tmux_says_who_is_attached_now() {
        let old = || Some("a 1 b 22".to_string());
        assert_eq!(current(old(), None), old());
        assert_eq!(current(old(), Some("-SSH_CONNECTION\n")), None);
        assert_eq!(
            current(None, Some("SSH_CONNECTION=c 2 d 22\n")),
            Some("c 2 d 22".into())
        );
        assert_eq!(current(Some(String::new()), None), None);
    }

    #[test]
    fn a_named_fleets_commands_carry_its_name() {
        let said =
            "run `agent-fleet setup --remove`, or `agent-fleet ui`; kill: agent-fleet kill 1";
        assert_eq!(in_fleet(said, "default"), said);
        assert_eq!(
            in_fleet(said, "tea"),
            "run `agent-fleet --instance tea setup --remove`, or `agent-fleet --instance tea ui`; \
             kill: agent-fleet --instance tea kill 1"
        );
        let ssh = instructions(Some("a 1 b 22"), None, HUB, None);
        let named = in_fleet(&ssh, "tea");
        assert_eq!(named.matches("agent-fleet ").count(), 2, "{named}");
        assert_eq!(
            named.matches("agent-fleet --instance tea ui").count(),
            2,
            "{named}"
        );
        let prose = "the agent-fleet repository";
        assert_eq!(in_fleet(prose, "tea"), prose);
    }

    #[test]
    fn the_docs_say_what_init_says() {
        for (name, doc) in [
            ("README.md", include_str!("../../README.md")),
            ("docs/GUIDE.md", include_str!("../../docs/GUIDE.md")),
        ] {
            assert!(doc.contains("The hub on your own server"), "{name}");
            assert!(doc.contains(STEPS), "{name} lacks the steps `init` prints");
        }
    }
}
