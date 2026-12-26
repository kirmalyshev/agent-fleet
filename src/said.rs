//! `eprintln!` for this program. std's panics when stderr cannot be written, as on a full disk or
//! when the pane that read it is gone, and a daemon must go on (#2272): this one loses the line.
//! A test build keeps std's, which the test harness captures.

#[cfg(not(test))]
macro_rules! eprintln {
    () => {
        let _ = std::io::Write::write_all(&mut std::io::stderr(), b"\n");
    };
    ($($arg:tt)+) => {{
        // `write_fmt` holds the lock for the whole line, and the arguments are read before it.
        let _ = std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!("{}\n", format_args!($($arg)+)),
        );
    }};
}
