//! What must run outside an agent's command (#2216): a hub, a host or a multiplexer server.
//! Started by the command of a limited agent, it would be in that command's scope, under its
//! cap, and end with it. Only one that finds itself there is moved, into a scope of its own with
//! no limit; anywhere else nothing changes. A scratch one stays inside.

use std::path::Path;

use crate::platform::groups;

/// Set for the services of `agent-fleet dev up`, which are scratch ones.
pub(crate) const DEV_SERVICE: &str = "AGENT_FLEET_DEV_SERVICE";

/// Whether a long-lived process with its data in `dir` is to leave the scope it is in.
fn leaves(in_command: bool, dev_service: bool, dir: Option<&Path>) -> bool {
    let scratch = dev_service || dir.is_some_and(crate::scratch_host::disposable_of_its_own);
    in_command && !scratch
}

fn here(dir: Option<&Path>) -> bool {
    // A test moves nothing of the machine that runs it.
    !cfg!(test)
        && leaves(
            groups::in_command_scope(),
            std::env::var_os(DEV_SERVICE).is_some(),
            dir,
        )
}

/// This process is a `what` that serves on: out of the command's scope, when it is in one. It
/// starts all the same when it cannot be moved.
pub(crate) fn leave(what: &str, data_dir: &Path) {
    if !here(Some(data_dir)) {
        return;
    }
    let scope = format!("agent-fleet-{what}-{}.scope", std::process::id());
    if let Err(e) = groups::leave_command_scope(&scope) {
        eprintln!(
            "agent-fleet {what}: stays in the scope of the command that started it, under its \
             limit: {e:#}"
        );
    }
}

/// What to put before the command that starts a server, to start it outside the command's scope:
/// empty where this process is in none, or where no scope can be made.
pub(crate) fn start_outside(dir: Option<&Path>) -> Vec<String> {
    if !here(dir) {
        return Vec::new();
    }
    let mut wrap = groups::scope_outside(true);
    let mut tried = super::tries(&wrap);
    if tried.as_ref().is_err_and(|why| why.contains("OOMPolicy")) {
        wrap = groups::scope_outside(false);
        tried = super::tries(&wrap);
    }
    match tried {
        Ok(()) => wrap,
        Err(why) => {
            eprintln!(
                "agent-fleet: the server starts in the scope of this command, under its limit: {why}"
            );
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_real_one_in_a_commands_scope_leaves_it() {
        // `/tmp` is where a scratch host's data is.
        let scratch = tempfile::tempdir_in("/tmp").unwrap();
        let real = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(leaves(true, false, Some(real)));
        assert!(leaves(true, false, None));
        assert!(!leaves(false, false, Some(real)));
        assert!(!leaves(true, true, Some(real)));
        assert!(!leaves(true, false, Some(scratch.path())));
        // `TMUX_TMPDIR=/tmp` is tmux's own default, the live server's.
        assert!(leaves(true, false, Some(Path::new("/tmp"))));
    }
}
