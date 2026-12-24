//! The invented agent in a scratch pane, named for the program the hub looks for. It shows what
//! it reads and writes every byte of it to the file given, so typing can be compared exactly.

use std::io::{Read, Write};

fn main() -> std::io::Result<()> {
    let path = std::env::args().nth(1).expect("claude <file>");
    let raw = std::process::Command::new("stty")
        .args(["raw", "-echo"])
        .status()?;
    assert!(raw.success(), "stty");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let mut out = std::io::stdout();
    out.write_all(b"demo agent ready\r\n> ")?;
    out.flush()?;
    let mut some = [0; 1024];
    loop {
        let n = std::io::stdin().read(&mut some)?;
        if n == 0 {
            return Ok(());
        }
        file.write_all(&some[..n])?;
        for &b in &some[..n] {
            match b {
                b'\r' => out.write_all(b"\r\n> ")?,
                0x7f => out.write_all(b"\x08 \x08")?,
                0x1b => out.write_all(b"^[")?,
                0..0x20 => out.write_all(&[b'^', b + 0x40])?,
                _ => out.write_all(&[b])?,
            }
        }
        out.flush()?;
    }
}
