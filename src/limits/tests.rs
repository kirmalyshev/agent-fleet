use super::*;

const TOTAL: u64 = 64 * GB;

#[test]
fn nothing_is_limited_unless_switched_on() {
    for off in [
        "",
        "[limits]\nagent_tasks = 9\n",
        "[limits]\non = false\n",
        "[limits]\non = []\n",
    ] {
        let l = of(off, TOTAL).unwrap();
        assert!(l.off(), "{off}");
        assert!(
            script(
                &l,
                false,
                Path::new("/d"),
                &Kernel::this(),
                &[agent("s-1", None)]
            )
            .is_none()
        );
    }
}

#[test]
fn the_switch_turns_on_one_agent_by_name_or_profile() {
    let agents = [
        agent("s-1", Some("p:one")),
        agent("s-2", None),
        agent("s-3", Some("heavy")),
    ];
    let l = of("[limits]\non = [\"s-2\", \"heavy\"]\n", TOTAL).unwrap();
    let text = script(&l, false, Path::new("/d"), &Kernel::this(), &agents).unwrap();
    assert!(!text.contains("af-s:s_2d1"), "{text}");
    assert!(
        text.contains("af-s:s_2d2") && text.contains("af-s:s_2d3"),
        "{text}"
    );
    assert!(!l.covers(&[GATE_NAME]));
}

#[test]
fn the_defaults_are_a_size_or_a_share_of_the_machine_and_a_setting_wins() {
    let l = of("", TOTAL).unwrap();
    assert_eq!((l.command.memory, l.agent.memory), (16 * GB, 24 * GB));
    assert_eq!((l.command.tasks, l.agent.tasks), (Some(6000), Some(8192)));
    assert_eq!(l.agent.swap, Some(2 * GB));
    let small = of("", 16 * GB).unwrap();
    assert_eq!(small.command.memory, 16 * GB / 100 * 60 / MB * MB);
    assert_eq!(small.agent.memory, 16 * GB / 100 * 75 / MB * MB);
    assert_eq!(l.all.memory, TOTAL / 100 * 85 / MB * MB);
    let set = "[limits]\ncommand_memory_gb = 40\ncommand_tasks = 7\nagent_memory_gb = 50\n\
               agent_swap_gb = 0\nagent_tasks = 100\nall_agents_memory_percent = 50\n";
    let l = of(set, TOTAL).unwrap();
    assert_eq!((l.command.memory, l.command.tasks), (40 * GB, Some(7)));
    assert_eq!(
        (l.agent.memory, l.agent.swap, l.agent.tasks),
        (50 * GB, Some(0), Some(100))
    );
    assert_eq!(l.all.memory, TOTAL / 100 * 50 / MB * MB);
}

#[test]
fn a_setting_that_cannot_work_or_is_misspelt_is_refused() {
    for bad in [
        "[limits]\nagent_memory = 3\n",
        "[limits]\nagent_tasks = 0\n",
        "[limits]\ncommand_memory_gb = 0\n",
        "[limits]\nall_agents_memory_percent = 101\n",
    ] {
        assert!(of(bad, TOTAL).is_err(), "{bad}");
    }
}

fn agent(name: &str, profile: Option<&str>) -> Agent {
    Agent {
        id: format!("agent:h/s/{name}"),
        pane: Some(format!("w{name}:p1")),
        profile: profile.map(str::to_string),
    }
}

#[test]
fn the_text_a_shell_keeps_is_the_same_with_limits_on_and_off() {
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join(COMMAND_ENV);
    command_env_file(dir.path(), "/s").unwrap();
    let kept = std::fs::read_to_string(&env).unwrap();
    for line in [None, Some("limit-me\n"), None] {
        write_line(dir.path(), "/s", line.map(str::to_string)).unwrap();
        assert_eq!(std::fs::read_to_string(&env).unwrap(), kept);
        assert_eq!(dir.path().join(COMMAND_LIMITS).exists(), line.is_some());
    }
}

#[test]
fn only_a_limited_agent_whose_group_stayed_empty_is_named() {
    let l = of("[limits]\non = [\"s-1\", \"s-2\", \"s-3\"]\n", TOTAL).unwrap();
    let agents = ["s-1", "s-2", "s-3", "s-4"].map(|n| agent(n, None));
    let kernel = Kernel {
        groups: "g".into(),
        own: "o".into(),
    };
    let line = script(&l, false, Path::new("/d"), &kernel, &agents).unwrap();
    let ids: Vec<&str> = agents.iter().map(|a| a.id.as_str()).collect();
    // s-1 held nothing, s-2 held something, s-3 has no group yet, s-4 is not limited.
    let peak = |slice: &str| match slice {
        s if s == agent_slice(false, ids[1]) => Some(7),
        s if s == agent_slice(false, ids[2]) => None,
        _ => Some(0),
    };
    assert_eq!(empty_of(&line, &ids, peak), [ids[0]]);
}

#[test]
fn no_two_agents_share_a_slice_and_no_session_takes_anothers() {
    let slice = |of: &str| agent_slice(false, &format!("agent:h/{of}"));
    for (one, other) in [("a/b_c", "a_b/c"), ("s/x-y", "s/x_y"), ("a/b-c", "a-b/c")] {
        assert_ne!(slice(one), slice(other), "{one} {other}");
    }
    for longer in ["a_b/c", "a-b/c", "a:b/c", "ab/c"] {
        assert!(
            !slice(longer).starts_with(&session_slices(false, "a")),
            "{longer}"
        );
    }
    assert!(slice("a/b").starts_with(&session_slices(false, "a")));
    // One part of a name alone: a `-` after `af-` would nest the slice.
    assert_eq!(slice("a-b/s-1").matches('-').count(), 1);
}

/// The line in the shells a program may use, with a stand-in for `busctl`.
#[cfg(target_os = "linux")]
mod line {
    use super::*;
    use std::process::Command;

    const SECRET: &str = "s3cr3t-token";

    struct Ran {
        out: String,
        err: String,
        calls: Vec<String>,
    }

    /// By full path: the line runs with a `PATH` of the test's own.
    fn shells() -> Vec<PathBuf> {
        ["sh", "bash", "zsh"]
            .into_iter()
            .filter_map(found)
            .collect()
    }

    fn found(tool: &str) -> Option<PathBuf> {
        ["/usr/bin", "/bin"]
            .iter()
            .map(|d| Path::new(d).join(tool))
            .find(|p| p.exists())
    }

    /// `times` commands, each in a shell of its own that sources the line first, `busctl`
    /// being `busctl` (`None`: there is none).
    fn run(shell: &Path, dir: &Path, busctl: Option<&str>, times: usize) -> Ran {
        run_after(shell, dir, busctl, times, "")
    }

    /// `run`, in shells that did `before` first.
    fn run_after(
        shell: &Path,
        dir: &Path,
        busctl: Option<&str>,
        times: usize,
        before: &str,
    ) -> Ran {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for tool in ["sleep", "timeout", "id", "mkdir"] {
            let _ = std::os::unix::fs::symlink(found(tool).unwrap(), bin.join(tool));
        }
        let (groups, own) = (dir.join("cg"), dir.join("own"));
        if !dir.join("older-layout").exists() {
            std::fs::create_dir_all(&groups).unwrap();
            std::fs::write(groups.join("cgroup.controllers"), "memory pids\n").unwrap();
        }
        std::fs::write(&own, "0::/login\n").unwrap();
        let kernel = Kernel {
            groups: crate::cmdline::sh_quote(&groups.to_string_lossy()),
            own: crate::cmdline::sh_quote(&own.to_string_lossy()),
        };
        let calls = dir.join("calls");
        if let Some(body) = busctl {
            let text = format!("#!/bin/sh\necho \"$*\" >>'{}'\n{body}\n", calls.display());
            crate::write_script(&bin.join("busctl"), &text);
        }
        let l = of("[limits]\non = true\n", TOTAL).unwrap();
        let line = dir.join("line.sh");
        let text = script(&l, false, dir, &kernel, &[agent("s-1", None)]).unwrap();
        std::fs::write(&line, text).unwrap();
        // The test's `PATH` is set by the command: zsh reads the machine's own files first.
        let (path, file) = (bin.display(), line.display());
        let command = format!("{before}PATH='{path}'; . '{file}'; KEY={SECRET} && echo ran");
        let (mut out, mut err) = (String::new(), String::new());
        for _ in 0..times {
            let got = Command::new(shell)
                .args(["-c", &command])
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HERDR_PANE_ID", "ws-1:p1")
                .output()
                .unwrap();
            out += &String::from_utf8_lossy(&got.stdout);
            err += &String::from_utf8_lossy(&got.stderr);
        }
        let calls = std::fs::read_to_string(&calls).unwrap_or_default();
        Ran {
            out,
            err,
            calls: calls.lines().map(str::to_string).collect(),
        }
    }

    fn note(dir: &Path) -> String {
        std::fs::read_to_string(dir.join(format!("{FAILED}af-s:s_2d1.slice"))).unwrap_or_default()
    }

    /// A `busctl` that does what the manager does: the shell's file then names the scope.
    fn moves(dir: &Path) -> String {
        format!(
            "for a; do case $a in afc-*) echo \"0::/x/$a\" >'{own}'; mkdir -p '{cg}/x/'\"$a\" ;; esac; done",
            own = dir.join("own").display(),
            cg = dir.join("cg").display(),
        )
    }

    #[test]
    fn a_shell_that_keeps_the_old_text_is_moved_while_limits_are_on_and_never_fails() {
        for shell in &shells() {
            let root = tempfile::tempdir().unwrap();
            // Writes the stand-ins and the line, in a folder their own quoting can take.
            let stands = root.path();
            run(shell, stands, Some(&moves(stands)), 0);
            let line = std::fs::read_to_string(stands.join("line.sh")).unwrap();
            let dir = stands.join("a data folder, it's");
            std::fs::create_dir_all(&dir).unwrap();
            let score = stands.join("score").display().to_string();
            command_env_file(&dir, &score).unwrap();
            // Read once, before the limits are on, and pasted before each command.
            let text = std::fs::read_to_string(dir.join(COMMAND_ENV)).unwrap();
            // zsh reads the machine's own files first, so the command sets it.
            let path = format!("PATH='{}'; ", stands.join("bin").display());
            let calls = || std::fs::read_to_string(stands.join("calls")).unwrap_or_default();
            let command = |limits: &str| {
                let before = calls().lines().count();
                let got = Command::new(shell)
                    .arg("-c")
                    .arg(format!("{path}true && {} && echo \"$$\"", text.trim()))
                    .env_clear()
                    .env("HERDR_PANE_ID", "ws-1:p1")
                    .env("PATH", "/usr/bin:/bin")
                    .output()
                    .unwrap();
                assert!(got.status.success(), "{shell:?} {limits}: {got:?}");
                assert_eq!(
                    String::from_utf8_lossy(&got.stderr),
                    "",
                    "{shell:?} {limits}"
                );
                let pid = String::from_utf8_lossy(&got.stdout).trim().to_string();
                assert!(!pid.is_empty(), "{shell:?} {limits}");
                let new: Vec<String> = calls().lines().skip(before).map(str::to_string).collect();
                (pid, new)
            };
            assert_eq!(command("off").1.len(), 0, "{shell:?}");
            write_line(&dir, &score, Some(line)).unwrap();
            let (pid, moved) = command("on");
            // The command's own shell, not the subshell that read the file.
            assert!(
                moved.len() == 1 && moved[0].contains(&format!(" PIDs au 1 {pid} ")),
                "{shell:?} {pid} {moved:?}"
            );
            write_line(&dir, &score, None).unwrap();
            assert_eq!(command("off again").1.len(), 0, "{shell:?}");
            let file = dir.join(COMMAND_LIMITS);
            for broken in ["", "(\n", "exit 3\n", "false\n"] {
                std::fs::write(&file, broken).unwrap();
                command(broken);
            }
            std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o000))
                .unwrap();
            command("unreadable");
        }
    }

    #[test]
    fn with_the_older_layout_of_groups_no_move_is_tried() {
        for shell in &shells() {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("older-layout"), "").unwrap();
            let ran = run(shell, dir.path(), Some("exit 0"), 3);
            assert_eq!(
                (ran.out, ran.calls.len()),
                ("ran\n".repeat(3), 0),
                "{shell:?}"
            );
        }
    }

    #[test]
    fn a_wait_that_runs_out_is_a_failure_and_two_stop_the_tries() {
        for shell in &shells() {
            let dir = tempfile::tempdir().unwrap();
            let ran = run(shell, dir.path(), Some("exit 0"), 3);
            assert_eq!(
                (ran.out, ran.calls.len()),
                ("ran\n".repeat(3), 2),
                "{shell:?}"
            );
            let note = note(dir.path());
            assert!(
                note.starts_with("2 ") && note.contains("did not move"),
                "{note}"
            );
        }
    }

    #[test]
    fn a_manager_without_oompolicy_gets_the_move_and_the_kernel_the_whole_command() {
        for shell in &shells() {
            let dir = tempfile::tempdir().unwrap();
            let old = format!(
                "case \"$*\" in *OOMPolicy*) echo 'Cannot set property OOMPolicy, or unknown property.' >&2; exit 1 ;; esac\n{}",
                moves(dir.path())
            );
            let ran = run(shell, dir.path(), Some(&old), 1);
            assert_eq!(
                (ran.out.as_str(), ran.calls.len()),
                ("ran\n", 2),
                "{shell:?}"
            );
            assert!(ran.calls[1].contains(" fail 7 PIDs "), "{:?}", ran.calls);
            let scope = std::fs::read_dir(dir.path().join("cg/x")).unwrap().next();
            let group = scope.unwrap().unwrap().path().join("memory.oom.group");
            assert_eq!(std::fs::read_to_string(group).unwrap(), "1\n", "{shell:?}");
        }
    }

    #[test]
    fn a_command_runs_and_hears_nothing_when_busctl_is_gone_broken_or_hangs() {
        for shell in &shells() {
            for busctl in [
                None,
                Some("echo no such manager >&2; exit 1"),
                Some("sleep 30"),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let ran = run(shell, dir.path(), busctl, 1);
                assert_eq!(
                    (ran.out.as_str(), ran.err.as_str()),
                    ("ran\n", ""),
                    "{shell:?} {busctl:?}"
                );
                assert!(note(dir.path()).starts_with("1 "), "{shell:?} {busctl:?}");
            }
        }
    }

    #[test]
    fn two_failures_in_a_row_stop_the_tries_for_a_while() {
        for shell in &shells() {
            let dir = tempfile::tempdir().unwrap();
            let ran = run(shell, dir.path(), Some("echo refused >&2; exit 1"), 4);
            assert_eq!(ran.calls.len(), 2, "{shell:?}");
            assert_eq!(ran.out, "ran\n".repeat(4), "{shell:?}");
            let note = note(dir.path());
            assert!(note.starts_with("2 ") && note.contains("refused"), "{note}");
        }
    }

    #[test]
    fn a_move_names_the_slice_and_the_caps_and_nothing_of_the_command() {
        for shell in &shells() {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join(format!("{FAILED}af-s:s_2d1.slice")),
                "1 0\n",
            )
            .unwrap();
            let ran = run(shell, dir.path(), Some(&moves(dir.path())), 1);
            assert_eq!(ran.out, "ran\n", "{shell:?}");
            let [call] = ran.calls.as_slice() else {
                panic!("{shell:?}: {:?}", ran.calls);
            };
            assert!(
                call.contains("StartTransientUnit") && call.contains(" afc-"),
                "{call}"
            );
            assert!(call.contains("Slice s af-s:s_2d1.slice "), "{call}");
            assert!(
                call.contains(&format!("MemoryMax t {} ", 16 * GB)),
                "{call}"
            );
            assert!(call.contains("TasksMax t 6000 0"), "{call}");
            assert!(!call.contains(SECRET) && !call.contains("KEY="), "{call}");
            // A move that went through forgets the one that failed.
            assert_eq!(note(dir.path()), "0 0\n", "{shell:?}");
        }
    }

    /// A note that is damaged stops no command, and is taken as none, so the limit comes back.
    #[test]
    fn a_damaged_note_stops_no_command_and_is_forgotten() {
        let notes: [&[u8]; 9] = [
            b"3 -\n",
            b"3 12.5\n",
            b"3 08\n",
            b"09 1\n",
            b"abc def\n",
            b"3\n",
            b"",
            b"\x00\xff\xfe\n",
            b"$(exit 7) x\n",
        ];
        for shell in &shells() {
            for flags in ["", "set -eu; "] {
                for bytes in notes {
                    let dir = tempfile::tempdir().unwrap();
                    let file = dir.path().join(format!("{FAILED}af-s:s_2d1.slice"));
                    std::fs::write(file, bytes).unwrap();
                    // One that refuses: after one that agrees the line waits for the move.
                    let ran = run_after(shell, dir.path(), Some("exit 1"), 1, flags);
                    let what = format!("{shell:?} {flags}{bytes:?}");
                    assert_eq!(
                        (ran.out.as_str(), ran.err.as_str()),
                        ("ran\n", ""),
                        "{what}"
                    );
                    assert_eq!(ran.calls.len(), 1, "{what}");
                    assert!(note(dir.path()).starts_with("1 "), "{what}");
                }
            }
        }
    }

    #[test]
    fn a_wrap_that_cannot_start_is_not_put_before_a_gate() {
        let gate = |w: &str| wrapped(vec![w.into()], Box::new(|| 0));
        assert!(gate("false").is_none());
        assert!(gate("no-such-program-here").is_none());
        assert!(gate("env").is_some());
    }
}

/// `setup` warns only where the person's own setting does not hold; `setup --check` and `doctor` say
/// every reason, with what it means and what to do.
#[test]
fn a_reason_for_no_limit_is_said_with_its_step() {
    let on = || of("[limits]\non = true\n", TOTAL);
    let off = || of("", TOTAL);
    let cannot = || Some("this system cannot".to_string());
    let warns = |why: &Option<NoLimit>| why.as_ref().is_some_and(NoLimit::against_the_file);

    assert_eq!(NoLimit::of(on(), || None), None);
    let switched_off = NoLimit::of(off(), || None);
    assert_eq!(switched_off, Some(NoLimit::SwitchedOff));
    assert!(!warns(&switched_off));
    // As on a Mac: said either way, a warning only to who switched them on.
    for (limits, wanted) in [(on(), true), (off(), false)] {
        let why = NoLimit::of(limits, cannot);
        assert_eq!(warns(&why), wanted);
        let said = why.unwrap().full(None);
        assert!(said.contains(": this system cannot. One that"), "{said}");
    }
    let unread = NoLimit::of(of("[limits]\non = 3\n", TOTAL), || None);
    assert!(warns(&unread));
    let unread = unread.unwrap();

    let dir = Some(Path::new("/s"));
    assert_eq!(
        NoLimit::SwitchedOff.full(dir),
        "agents here have no memory or process limit: they are switched off. One that uses too \
         much can slow or stop this computer. To limit them, set `on = true` under `[limits]` in \
         /s/fleet.toml"
    );
    assert!(
        unread
            .full(dir)
            .ends_with("Mend `[limits]` in /s/fleet.toml")
    );
}
