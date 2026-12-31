use super::ring::{Users, biggest, said};
use super::serve::{NOTES, NOTES_KEPT, Reader, note, receivers};
use super::*;

fn at(min: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000 + 60 * min, 0).unwrap()
}

/// A calm machine of 24 GB and 12 cores.
fn calm(min: i64) -> Look {
    Look {
        at: at(min),
        cores: 12,
        load1: 3.0,
        memory_free: Some(9 * GIB),
        memory_total: 24 * GIB,
        swap_used: 2 * GIB,
        disk_free: Some(60 * GB),
        disk_total: 500 * GB,
        word: MemoryWord::Level(1),
    }
}

/// Every minute from `from` to `to`, the look `of` gives; what was to be told, with its minute.
fn run(w: &mut Watch, from: i64, to: i64, of: impl Fn(i64) -> Look) -> Vec<(i64, What, News)> {
    let mut out = Vec::new();
    for min in from..=to {
        for (what, news) in w.look(of(min), Freeing::default()) {
            w.told(what, news, true);
            out.push((min, what, news));
        }
    }
    out
}

fn deep_in_swap(min: i64) -> Look {
    Look {
        memory_free: Some(5 * GIB),
        swap_used: 84 * GIB / 10,
        load1: 24.0,
        ..calm(min)
    }
}

/// #3161's numbers: a line of free memory alone never spoke there.
#[test]
fn deep_swap_with_little_free_rings_once_and_once_when_it_is_over() {
    let mut w = Watch::default();
    let news = run(&mut w, 0, 300, |m| match m {
        20..=100 => deep_in_swap(m),
        _ => calm(m),
    });
    assert_eq!(
        news,
        [
            (30, What::Memory, News::Short),
            (161, What::Memory, News::Over)
        ]
    );
}

#[test]
fn swap_alone_or_little_free_alone_is_silent() {
    let much_swap = |m| Look {
        swap_used: 15 * GIB,
        ..calm(m)
    };
    assert_eq!(run(&mut Watch::default(), 0, 200, much_swap), []);
    let little = |m| Look {
        memory_free: Some(5 * GIB),
        ..calm(m)
    };
    assert_eq!(run(&mut Watch::default(), 0, 200, little), []);
}

#[test]
fn a_build_that_goes_again_is_no_alarm() {
    let build = |m| match m % 40 {
        0..9 => Look {
            load1: 70.0,
            ..deep_in_swap(m)
        },
        _ => calm(m),
    };
    assert_eq!(run(&mut Watch::default(), 0, 400, build), []);
}

#[test]
fn the_systems_word_rings_by_itself_when_critical_and_needs_a_second_sign_as_a_warning() {
    let word = |word| move |m| Look { word, ..calm(m) };
    let news = run(&mut Watch::default(), 0, 30, word(MemoryWord::Level(4)));
    assert_eq!(news, [(1, What::Memory, News::Critical)]);
    let warning = word(MemoryWord::Level(2));
    assert_eq!(run(&mut Watch::default(), 0, 300, warning), []);
    let both = |m| Look {
        memory_free: Some(5 * GIB),
        ..word(MemoryWord::Level(2))(m)
    };
    let news = run(&mut Watch::default(), 0, 30, both);
    assert_eq!(news, [(5, What::Memory, News::Short)]);
    // Linux: how long programs waited for memory.
    let news = run(
        &mut Watch::default(),
        0,
        30,
        word(MemoryWord::Waiting(11.0)),
    );
    assert_eq!(news, [(5, What::Memory, News::Short)]);
    let little = word(MemoryWord::Waiting(9.0));
    assert_eq!(run(&mut Watch::default(), 0, 300, little), []);
}

/// An open episode must not hide that it gets much worse, and says so once.
#[test]
fn a_shortage_that_becomes_critical_rings_once_more_and_never_a_third_time() {
    let mut w = Watch::default();
    let news = run(&mut w, 0, 700, |m| match m {
        300..=310 | 330..=340 | 400..=420 => Look {
            memory_free: Some(2 * GIB),
            ..deep_in_swap(m)
        },
        // Well for less than the hour in between.
        350..=380 => calm(m),
        0..=500 => deep_in_swap(m),
        _ => calm(m),
    });
    assert_eq!(
        news,
        [
            (10, What::Memory, News::Short),
            (301, What::Memory, News::Critical),
            (561, What::Memory, News::Over)
        ]
    );
    // Critical at once: the lesser word does not follow it.
    let news = run(&mut Watch::default(), 0, 100, |m| match m {
        0..=5 => Look {
            memory_free: Some(2 * GIB),
            ..deep_in_swap(m)
        },
        _ => deep_in_swap(m),
    });
    assert_eq!(news, [(1, What::Memory, News::Critical)]);
}

/// An episode can stand open for days: a second emergency in it is not silent.
#[test]
fn critical_counts_anew_once_the_machine_was_out_of_it_for_six_hours() {
    let critical = |m| Look {
        memory_free: Some(2 * GIB),
        ..deep_in_swap(m)
    };
    for (again, rings) in [(400, 2), (478, 2), (479, 3), (3000, 3)] {
        let mut w = Watch::default();
        let news = run(&mut w, 0, again + 10, |m| match m {
            100..=119 => critical(m),
            _ if m >= again => critical(m),
            _ => deep_in_swap(m),
        });
        let what: Vec<_> = news.iter().map(|n| n.2).collect();
        let want = [News::Short, News::Critical, News::Critical];
        assert_eq!(what, want[..rings], "{again}: {news:?}");
    }
    // One that goes on for longer is still one.
    let news = run(&mut Watch::default(), 0, 1000, critical);
    assert_eq!(news, [(1, What::Memory, News::Critical)]);
}

/// Every line is reached on a small machine, from both sides, and a calm one is silent.
#[test]
fn small_machines_and_those_with_no_swap_ring_and_end() {
    for memory in [2, 4, 8, 16, 64, 512] {
        let total = memory * GIB;
        let idle = |m| Look {
            memory_total: total,
            memory_free: Some(total * 40 / 100),
            swap_used: 0,
            ..calm(m)
        };
        assert_eq!(run(&mut Watch::default(), 0, 200, idle), [], "{memory}");
        let news = run(&mut Watch::default(), 0, 200, |m| match m {
            10..=50 => Look {
                memory_free: Some(total.min(MEMORY_COUNTED) * 9 / 100),
                ..idle(m)
            },
            _ => idle(m),
        });
        let want = [
            (11, What::Memory, News::Critical),
            (111, What::Memory, News::Over),
        ];
        assert_eq!(news, want, "{memory}");
    }
    // A tenth of a very large machine is no shortage.
    let large = |m| Look {
        memory_total: 512 * GIB,
        memory_free: Some(30 * GIB),
        ..calm(m)
    };
    assert_eq!(run(&mut Watch::default(), 0, 200, large), []);

    for disk in [8, 32, 64, 256, 2000] {
        let total = disk * GB;
        let with = |m, thousandths: u64| Look {
            disk_total: total,
            disk_free: Some(total * thousandths / 1000),
            ..calm(m)
        };
        let fifth = |m| with(m, 200);
        assert_eq!(run(&mut Watch::default(), 0, 200, fifth), [], "{disk}");
        let news = run(&mut Watch::default(), 0, 300, |m| match m {
            10..=50 => Look {
                disk_free: Some(total / 2000),
                ..fifth(m)
            },
            _ => fifth(m),
        });
        let want = [
            (10, What::Disk, News::Critical),
            (231, What::Disk, News::Over),
        ];
        assert_eq!(news, want, "{disk}");
    }
}

#[test]
fn memory_and_disk_ring_before_the_limit_when_the_trend_leads_there() {
    // From 9 GB down by 0.15 GB a minute: under a fifth at minute 28.
    let falls = |m: i64| Look {
        memory_free: Some((9 * GIB).saturating_sub(m as u64 * GIB * 15 / 100)),
        ..calm(m)
    };
    let news = run(&mut Watch::default(), 0, 60, falls);
    let (min, what, _) = news[0];
    assert_eq!((news[0].2, what), (News::Short, What::Memory));
    assert!(falls(min).memory_free > Some(24 * GIB / 20), "{min}");
    // The same place with no way down is silent.
    let flat = |m| Look {
        memory_free: Some(24 * GIB * 19 / 100),
        ..calm(m)
    };
    assert_eq!(run(&mut Watch::default(), 0, 200, flat), []);

    let fills = |m: i64| Look {
        disk_free: Some((30 * GB).saturating_sub(m as u64 * GB / 2)),
        ..calm(m)
    };
    // The host begins to free space at 15 GB, which does not help.
    let mut w = Watch::default();
    let mut rang = None;
    for min in 0..60 {
        let freeing = Freeing {
            began: (min >= 30).then(|| at(30)),
            ..Freeing::default()
        };
        if let Some(&(what, news)) = w.look(fills(min), freeing).first() {
            rang = Some((min, what, news));
            break;
        }
    }
    let (min, what, news) = rang.unwrap();
    assert_eq!((what, news), (What::Disk, News::Short));
    assert!(fills(min).disk_free > Some(5 * GB), "{min}");
}

fn full(free: u64) -> impl Fn(i64) -> Look {
    move |m| Look {
        disk_free: Some(free),
        ..calm(m)
    }
}

/// The host frees space first, and its own message about a full disk (#577) is the one that
/// goes out when it cannot.
#[test]
fn a_short_disk_rings_only_when_the_hosts_own_sweep_did_not_help() {
    let look = |w: &mut Watch, min, f: Freeing| {
        let news = w.look(full(4 * GB)(min), f);
        for &(what, n) in &news {
            w.told(what, n, true);
        }
        news
    };
    let began = Freeing {
        began: Some(at(3)),
        ..Freeing::default()
    };
    let mut w = Watch::default();
    for min in 0..13 {
        let f = if min < 3 { Freeing::default() } else { began };
        assert_eq!(look(&mut w, min, f), [], "{min}");
    }
    assert_eq!(look(&mut w, 13, began), [(What::Disk, News::Short)]);
    assert!(w.has_told(What::Disk));

    // The sweep spoke first: no ring, and still one word when it is over.
    let mut w = Watch::default();
    let spoke = Freeing {
        said: Some(at(8)),
        ..began
    };
    for min in 0..60 {
        let f = if min < 8 { began } else { spoke };
        assert_eq!(look(&mut w, min, f), [], "{min}");
    }
    assert_eq!(run(&mut w, 60, 300, calm), [(240, What::Disk, News::Over)]);

    // Nearly full: no wait.
    let news = run(&mut Watch::default(), 0, 20, full(GB));
    assert_eq!(news, [(0, What::Disk, News::Critical)]);
    // No sweep begins: it is not waited for without end.
    let news = run(&mut Watch::default(), 0, 60, full(4 * GB));
    assert_eq!(news, [(25, What::Disk, News::Short)]);
}

#[test]
fn load_rings_after_a_quarter_of_an_hour() {
    let loaded = |m| Look {
        load1: 37.0,
        ..calm(m)
    };
    let news = run(&mut Watch::default(), 0, 60, loaded);
    assert_eq!(news, [(15, What::Load, News::Short)]);
    let under = |m| Look {
        load1: 35.0,
        ..calm(m)
    };
    assert_eq!(run(&mut Watch::default(), 0, 200, under), []);
}

#[test]
fn what_cannot_be_read_is_no_shortage() {
    let blind = |m| Look {
        cores: 0,
        load1: 99.0,
        memory_free: None,
        memory_total: 0,
        swap_used: 0,
        disk_free: None,
        disk_total: 0,
        word: MemoryWord::Silent,
        ..calm(m)
    };
    assert_eq!(run(&mut Watch::default(), 0, 200, blind), []);
}

#[test]
fn it_goes_short_again_inside_the_hour_without_a_second_ring() {
    let mut w = Watch::default();
    let news = run(&mut w, 0, 400, |m| match m {
        0..=30 | 70..=100 => deep_in_swap(m),
        _ => calm(m),
    });
    assert_eq!(
        news,
        [
            (10, What::Memory, News::Short),
            (161, What::Memory, News::Over)
        ]
    );
}

#[test]
fn a_restart_in_any_state_neither_rings_twice_nor_forgets_the_end() {
    let of = |m| match m {
        0..=60 => deep_in_swap(m),
        _ => calm(m),
    };
    for stop in 0..130 {
        let dir = tempfile::tempdir().unwrap();
        let mut w = Watch::load(dir.path());
        let mut all = run(&mut w, 0, stop, of);
        w.save(dir.path());
        all.extend(run(&mut Watch::load(dir.path()), stop + 1, 300, of));
        let what: Vec<_> = all.iter().map(|n| (n.1, n.2)).collect();
        assert_eq!(
            what,
            [(What::Memory, News::Short), (What::Memory, News::Over)],
            "{stop}"
        );
        assert!(all[0].0 <= 20 && all[1].0 <= 130, "{stop}: {all:?}");
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(FILE), "{").unwrap();
    assert_eq!(run(&mut Watch::load(dir.path()), 0, 9, deep_in_swap), []);
}

#[test]
fn a_sleep_starts_the_wait_anew() {
    let mut w = Watch::default();
    assert_eq!(run(&mut w, 0, 8, deep_in_swap), []);
    assert_eq!(run(&mut w, 100, 109, deep_in_swap), []);
    assert_eq!(
        run(&mut w, 110, 110, deep_in_swap),
        [(110, What::Memory, News::Short)]
    );
}

#[test]
fn a_ring_that_was_not_sent_is_tried_again_and_one_never_sent_has_no_end() {
    let mut w = Watch::default();
    let mut tried = 0;
    for min in 0..=20 {
        for (what, news) in w.look(deep_in_swap(min), Freeing::default()) {
            w.told(what, news, false);
            tried += 1;
        }
    }
    assert_eq!(tried, 11, "each look from minute 10 on");
    assert_eq!(run(&mut w, 21, 200, calm), []);
}

/// The only moves there are; every writer asks this table.
#[test]
fn the_table_of_moves() {
    use Phase::*;
    let all = [Calm, Building, Short, Critical, Easing];
    let allowed: Vec<_> = all
        .iter()
        .flat_map(|a| all.iter().map(move |b| (*a, *b)))
        .filter(|(a, b)| a.may_become(*b))
        .collect();
    assert_eq!(
        allowed,
        [
            (Calm, Building),
            (Building, Calm),
            (Building, Short),
            (Building, Critical),
            (Short, Critical),
            (Short, Easing),
            (Critical, Short),
            (Critical, Easing),
            (Easing, Calm),
            (Easing, Short),
            (Easing, Critical),
        ]
    );
}

fn users() -> Users {
    let p = |name: &str, tenths: u64, fleets, whole| {
        (name.to_string(), tenths * GIB / 10, fleets, whole)
    };
    biggest([
        p("browser", 40, false, true),
        p("browser", 70, false, true),
        p("cargo", 20, true, true),
        p("node", 15, true, true),
        p("node", 5, false, true),
        p("login", 1, false, false),
        p("small", 1, false, true),
        p("tiny", 0, false, true),
    ])
}

#[test]
fn a_message_has_the_numbers_the_biggest_and_what_to_do() {
    let text = said(
        "h",
        What::Memory,
        News::Short,
        &deep_in_swap(0),
        &users().words(27 * GIB),
        &[],
    );
    for part in [
        "5.0 GB of 24.0 GB",
        "swap 8.4 GB",
        "browser 11.0 GB, cargo 2.0 GB (the fleet's), node 2.0 GB (1.5 GB of it the fleet's)",
        "together 15.2 GB of the 27.0 GB in use",
        "1 process could be read only in part",
        "Start no new agents and no heavy work on h for the next hour. Then look again with \
         `agent-fleet top` on that machine: they may start when under 18.0 GB of memory is used, \
         also before the message that it is over.",
        "only the operator can close",
    ] {
        assert!(text.contains(part), "{part:?} is not in: {text}");
    }
    let text = said("h", What::Memory, News::Critical, &deep_in_swap(0), "", &[]);
    assert!(text.starts_with("MACHINE CRITICAL on h: memory"), "{text}");
    let text = said("h", What::Disk, News::Over, &calm(0), "", &[]);
    assert!(text.starts_with("MACHINE OK on h: disk"), "{text}");
    assert!(
        text.ends_with("New agents and heavy work may start there."),
        "{text}"
    );
    // Another episode is open, and the machine can be used all the same.
    let text = said("h", What::Disk, News::Over, &calm(0), "", &[What::Memory]);
    assert!(
        text.ends_with("New agents and heavy work may start there."),
        "{text}"
    );
    let text = said(
        "h",
        What::Disk,
        News::Over,
        &deep_in_swap(0),
        "",
        &[What::Memory],
    );
    assert!(
        text.contains("Still short there: memory. Start no new"),
        "{text}"
    );
    // Two that are short: both numbers, in the units of `agent-fleet top`.
    let both = Look {
        load1: 40.0,
        ..full(4 * GB)(0)
    };
    let text = said("h", What::Disk, News::Short, &both, "", &[What::Load]);
    let when = "when over 10.0 GB of disk is free and the load is under 36, also";
    assert!(text.contains(when), "{text}");
}

/// A full disk: its own words, kinds and no folder, and what the host did itself.
#[test]
fn a_full_disk_is_said_by_kind_with_what_the_host_freed() {
    use super::ring::{by_disk, freed};
    let entry = |root: &str, gb: u64| serde_json::json!({"root": root, "path": "/home/u/private", "bytes": gb * GB});
    let disk = serde_json::json!({
        "sampled_at": at(0), "breakdown_at": at(0),
        "breakdown": [entry("worktrees", 20), entry("cache", 93), entry("worktrees", 28)],
    });
    let disk: crate::event::DiskReport = serde_json::from_value(disk).unwrap();
    let kinds = by_disk(Some(&disk), at(10));
    assert!(
        kinds.contains("What fills it: cache 93.0 GB, worktrees 48.0 GB;"),
        "{kinds}"
    );
    assert!(!kinds.contains("private"), "{kinds}");
    assert!(by_disk(Some(&disk), at(200)).contains("measured 3 h ago"));
    assert_eq!(by_disk(None, at(0)), "");

    let f = Freeing {
        began: Some(at(0)),
        ..Freeing::default()
    };
    assert!(freed(f).contains("has been freeing space since"));
    let done = Freeing {
        done: Some(at(5)),
        ..f
    };
    assert!(
        freed(done).contains("found nothing it may delete; what it kept"),
        "{}",
        freed(done)
    );
    let some = Freeing {
        freed: 12 * GB,
        ..done
    };
    assert!(
        freed(some).contains("freed 12.0 GB and at"),
        "{}",
        freed(some)
    );
    assert!(freed(some).contains("found nothing more it may delete"));
    let text = said(
        "h",
        What::Disk,
        News::Critical,
        &full(GB)(0),
        &freed(some),
        &[],
    );
    assert!(
        text.starts_with("MACHINE CRITICAL on h: disk is nearly full"),
        "{text}"
    );
}

/// The message goes into the log: a program's name, never what it was started with.
#[test]
fn a_name_carries_no_title_and_no_folder() {
    use super::ring::plain;
    assert_eq!(plain("sshd: someone@pts/3"), "sshd");
    assert_eq!(plain("/opt/x/browser"), "browser");
    assert_eq!(plain("tmux: server"), "tmux");
    assert_eq!(plain("Web Content"), "Web Content");
    assert_eq!(plain(""), "?");
}

/// The host ends, and takes its update, also while a reading never comes back.
#[test]
fn a_reading_that_never_comes_back_does_not_hold_the_end_of_the_host() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let read = runtime.block_on(async {
        let mut r = Reader::new("test", std::time::Duration::from_millis(100));
        r.read(|| std::thread::sleep(std::time::Duration::from_secs(60)))
            .await
    });
    assert_eq!(read, None);
    let began = std::time::Instant::now();
    drop(runtime);
    assert!(began.elapsed().as_secs() < 10, "{:?}", began.elapsed());
}

/// A look that hangs or panics is lost alone.
#[tokio::test]
async fn the_reading_outlives_a_look_that_hangs_and_one_that_panics() {
    let limit = std::time::Duration::from_millis(200);
    let mut r = Reader::new("test", limit);
    let (end, hangs) = std::sync::mpsc::channel::<()>();
    assert_eq!(
        r.read(move || {
            let _ = hangs.recv();
        })
        .await,
        None
    );
    let mut r2 = Reader::new("test", limit);
    assert_eq!(
        r2.read(|| -> u8 { panic!("a look that panics") }).await,
        None
    );
    assert_eq!(r2.read(|| 7).await, Some(7));
    assert_eq!(r.read(|| ()).await, Some(()), "the next one is read");
    drop(end);
}

/// #3161: the numbers behind the rules, for whoever checks them; numbers alone, and never more
/// than two weeks of them.
#[test]
fn the_notes_hold_numbers_only_and_stay_small() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(NOTES), "1 2 3\n".repeat(NOTES_KEPT - 1)).unwrap();
    let last = 5;
    for n in 0..last {
        note(dir.path(), &deep_in_swap(n * 5));
    }
    let text = std::fs::read_to_string(dir.path().join(NOTES)).unwrap();
    assert_eq!(text.lines().count(), NOTES_KEPT);
    let end = text.lines().last().unwrap();
    assert!(end.contains(&(84 * GIB / 10).to_string()), "{end}");
    assert!(end.starts_with(&at((last - 1) * 5).timestamp().to_string()));
    let odd = text
        .chars()
        .find(|c| !(c.is_ascii_digit() || " .-\n".contains(*c)));
    assert_eq!(odd, None);
}

#[test]
fn with_no_coordinator_up_the_leads_of_this_machine_are_told_too() {
    use crate::event::{Actor, ActorKind, AgentRole, AgentUp, Envelope, Known, Level};
    let mut s = crate::state::State::default();
    let up = |s: &mut crate::state::State, agent: &str, level| {
        let host = agent["agent:".len()..].split('/').next().unwrap();
        for body in [
            Known::AgentUp(AgentUp {
                agent: agent.into(),
                host: host.into(),
                kind: None,
                state: crate::event::AgentState::Idle,
                pane: None,
            }),
            Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: None,
                domain: None,
            }),
        ] {
            let actor = Actor {
                kind: ActorKind::Host,
                id: format!("host:{host}"),
            };
            s.apply(&Envelope::new(actor, "p", body).into_event());
        }
    };
    up(&mut s, "agent:h/s/lead", Level::DomainLead);
    up(&mut s, "agent:h/s/worker", Level::Implementer);
    up(&mut s, "agent:far/s/lead", Level::DomainLead);
    assert_eq!(receivers(&s, "h"), ["coordinator", "agent:h/s/lead"]);
    up(&mut s, "agent:far/s/root", Level::RootCoordinator);
    assert_eq!(receivers(&s, "h"), ["coordinator"]);
}
