//! The one switch over what writes something new of #2823 (links, rules, a merge mode). An older
//! hub or host cannot read it, so it stays off until every one runs a release that does.

/// On since the releases that read it run everywhere; off, what would write is neither shown
/// nor offered.
pub const WRITERS_ON: bool = true;

/// The switch over a goal's stages (#3035), its own: off until both hubs and every host run a
/// release that reads them. Off, the hub refuses to log any of their events.
pub const STAGES_ON: bool = false;

/// Refuses a command that would write `what` while the switch is off.
pub fn require(what: &str) -> anyhow::Result<()> {
    require_if(WRITERS_ON, what)
}

pub(crate) fn require_if(on: bool, what: &str) -> anyhow::Result<()> {
    if !on {
        anyhow::bail!("this release does not write {what} yet");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn what_is_new_is_written() {
        const { assert!(super::WRITERS_ON) }
        const { assert!(!super::STAGES_ON) }
        super::require("a link").unwrap();
    }

    #[test]
    fn with_the_switch_off_a_command_says_the_release_does_not_write_it() {
        let why = super::require_if(false, "a link").unwrap_err().to_string();
        assert_eq!(why, "this release does not write a link yet");
        super::require_if(true, "a link").unwrap();
    }
}
