//! The one switch over what writes something new of #2823 (links, rules, a merge mode). An older
//! hub or host cannot read it, so it stays off until every one runs a release that does.

/// Off: what would write is neither shown nor offered.
pub const WRITERS_ON: bool = false;

#[cfg(test)]
mod tests {
    #[test]
    fn nothing_new_is_written_yet() {
        const { assert!(!super::WRITERS_ON) }
    }
}
