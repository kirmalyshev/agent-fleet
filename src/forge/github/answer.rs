//! One `gh` whose exit code and 404 the caller reads.

use anyhow::{Result, bail};
use std::time::Duration;

/// `gh args`' stdout; Err carries its stderr. `ok_codes` are exit codes that still answer
/// (`gh pr checks` exits 8 while checks are pending). A 404 is [`crate::forge::NotFound`].
pub async fn answer(bin: &str, args: &[&str], ok_codes: &[i32], limit: Duration) -> Result<String> {
    let out = super::output(bin, args, limit).await?;
    let code = out.status.code().unwrap_or(-1);
    // An allowed failure still has to answer: empty stdout is the plain failure it looks like.
    if !out.status.success() && (!ok_codes.contains(&code) || out.stdout.is_empty()) {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let what = format!("gh {}: {err}", args.join(" "));
        // Only gh's own words decide a 404, never the arguments (a branch named `fix-404`).
        if err.contains("(HTTP 404)") {
            return Err(anyhow::Error::new(crate::forge::NotFound).context(what));
        }
        bail!("{what}");
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
