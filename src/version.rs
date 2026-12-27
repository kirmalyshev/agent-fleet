//! The version a binary carries (#2003): `build.rs` names it, and the updater and the followers
//! compare versions. Uses no other module, since `build.rs` compiles it by itself.

/// The numbers of a version, `0.1.2`, or of the tag that names one, `0.1.2` or `v0.1.2`.
pub(crate) fn triple(v: &str) -> Option<(u64, u64, u64)> {
    // Digits only: `parse` alone takes a `+` too.
    let number = |p: &str| {
        let digits = !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| p.parse().ok()).flatten()
    };
    let mut n = v.strip_prefix('v').unwrap_or(v).split('.').map(number);
    match (n.next()?, n.next()?, n.next()?, n.next()) {
        (Some(a), Some(b), Some(c), None) => Some((a, b, c)),
        _ => None,
    }
}

/// The version to build in: `given` (`AGENT_FLEET_RELEASE`, from the updater or CI), else the
/// highest release among the tags `on` the commit, else `<number>+main`: no release, and the one
/// it stands after (the highest tag of its ancestors, `before`; with none to see, `Cargo.toml`'s).
/// `triple` reads no such number, so it is never taken for a release. A `given` that is no version
/// is refused.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn named(
    given: Option<&str>,
    on: &str,
    before: &str,
    cargo: &str,
) -> Result<String, String> {
    let written = |(a, b, c)| format!("{a}.{b}.{c}");
    let highest = |tags: &str| tags.lines().filter_map(triple).max().map(written);
    match given.filter(|g| !g.is_empty()) {
        Some(g) => triple(g)
            .map(written)
            .ok_or_else(|| format!("AGENT_FLEET_RELEASE is no version: {g:?}")),
        None => Ok(highest(on).unwrap_or_else(|| {
            format!("{}+main", highest(before).unwrap_or_else(|| cargo.into()))
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_version_is_the_one_given_else_the_tags_else_the_crates() {
        let name = |given, on| named(given, on, "", "0.1.1");
        assert_eq!(name(Some("v0.1.7"), "0.1.3").unwrap(), "0.1.7");
        assert_eq!(
            name(None, "v0.1.9\n0.1.10\nbuild-abc\n1.0").unwrap(),
            "0.1.10"
        );
        for not_a_release in ["+1.2.3", "1.2.3-rc1", "vv1.2.3", "1.2", "1..3"] {
            assert_eq!(triple(not_a_release), None, "{not_a_release}");
        }
        for none in [None, Some("")] {
            assert_eq!(name(none, "build-abc").unwrap(), "0.1.1+main");
        }
        assert!(name(Some("next"), "").is_err());
        // After a release: the highest one among the ancestors, marked.
        assert_eq!(
            named(None, "build-abc", "v0.1.2\n0.1.5\nbuild-def", "0.1.1").unwrap(),
            "0.1.5+main"
        );
        assert_eq!(triple("0.1.5+main"), None);
    }
}
