//! #2234: the Mac job that sets up the released program runs by hand and by choice alone.

#[test]
fn the_released_program_is_set_up_on_a_mac_only_when_chosen_by_hand() {
    let text = include_str!("../.github/workflows/setup-clean.yml");
    let job = |name: &str| {
        let at = text.find(&format!("\n  {name}:\n")).expect(name);
        let rest = &text[at + 1..];
        // Up to the next job: a line indented by two spaces that is no comment.
        let next = rest.match_indices("\n  ").find(|(i, _)| {
            let line = &rest[i + 3..];
            line.starts_with(|c: char| c.is_ascii_lowercase())
        });
        &rest[..next.map_or(rest.len(), |(i, _)| i)]
    };
    let released = job("released-program");
    assert!(released.contains(
        "    if: github.event_name == 'workflow_dispatch' && \
         inputs.program == 'the released program'\n"
    ));
    assert!(released.contains("run: scripts/setup-released.sh \"$MUX\""));
    assert!(text.contains("default: herdr\n"));
    // The other Mac job then stays away: there are five Macs.
    assert!(job("apple-silicon").contains("inputs.program != 'the released program'"));
    assert!(text.contains("default: this commit's build\n"));
}

/// #1563: the Linux jobs restore what `host-install` of main saves, built with its settings, and
/// save nothing (`of:`).
#[test]
fn the_linux_setup_jobs_restore_the_host_install_cache_as_it_was_built() {
    let setup = include_str!("../.github/workflows/setup-clean.yml");
    let rust = include_str!("../.github/workflows/rust.yml");
    let cache = "    - uses: ./.github/actions/rust-cache\n      with:\n        of: host-install\n";
    assert_eq!(setup.matches(cache).count(), 2);
    for setting in ["CARGO_INCREMENTAL", "CARGO_PROFILE_DEV_DEBUG"] {
        let of = |text: &str| {
            let (top, _) = text.split_once("\njobs:\n").expect("jobs");
            let line = top.lines().find(|l| l.trim_start().starts_with(setting));
            line.expect(setting).to_string()
        };
        assert_eq!(of(setup), of(rust));
    }
}
