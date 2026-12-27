//! A program made on GitHub, taken instead of building one (#2374): fetched, checked against its
//! attestation, and only then handed back. Nothing here runs it.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// Where programs are and who is asked about them.
#[derive(Debug, Clone)]
pub(crate) struct Download {
    pub gh: PathBuf,
    /// `https://github.com`, and the API beside it.
    pub web: String,
    pub api: String,
    /// `owner/repo`.
    pub slug: String,
    /// The program's file name on a release.
    pub asset: &'static str,
    /// A held release before this commit is built, not downloaded.
    pub reads_clone: String,
}

/// One commit's program: the release that holds it, and the run that attests it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Source {
    pub commit: String,
    tag: String,
    workflow: &'static str,
    git_ref: String,
}

impl Source {
    /// What CI publishes of a commit of `main` once its Linux checks are green.
    pub fn of_main(commit: &str) -> Self {
        Self {
            commit: commit.into(),
            tag: format!("linux-{commit}"),
            workflow: ".github/workflows/rust.yml",
            git_ref: "refs/heads/main".into(),
        }
    }

    /// A release's own file. Its workflow runs on a branch made at the commit, so the ref says
    /// nothing by itself: the caller has seen that `commit` is on `main`.
    pub fn of_release(version: &str, commit: &str) -> Self {
        Self {
            commit: commit.into(),
            tag: version.into(),
            workflow: ".github/workflows/release-build.yml",
            git_ref: format!("refs/heads/release-candidate/{version}"),
        }
    }
}

/// What a fetch brought.
#[derive(Debug, PartialEq)]
pub(crate) enum Got {
    /// Attested by the run the source names.
    File,
    /// Nothing to check, or an answer no later look changes: the commit may be built instead.
    Missing(String),
    /// GitHub did not answer, or `gh` made no check: the next look tries again.
    Unreached(String),
    /// The check failed. The file is removed, and the commit is not to be built either.
    Bad(String),
}

/// A file of tens of MB on a slow line.
const FETCH: Duration = Duration::from_secs(10 * 60);
const ASK: Duration = Duration::from_secs(60);
const VERIFY: Duration = Duration::from_secs(2 * 60);
/// What `gh attestation verify` says once it has checked and refused, each tried with 2.108 on a
/// release's file: a changed file or another signer, another ref, signer digest or source digest.
/// Anything else is a check that was not made.
const REFUSED: [&str; 4] = [
    "Error: verifying with issuer",
    "Error: expected SourceRepositoryRef",
    "Error: expected BuildSignerDigest",
    "Error: expected SourceRepositoryDigest",
];

fn client(limit: Duration) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent("agent-fleet")
        .connect_timeout(Duration::from_secs(20))
        .timeout(limit)
        .build()
}

impl Download {
    fn url(&self, of: &Source) -> String {
        format!(
            "{}/{}/releases/download/{}/{}",
            self.web, self.slug, of.tag, self.asset
        )
    }

    /// Whether this `gh` can make the check: an older one lacks the flags, or the command.
    pub async fn usable(&self) -> bool {
        let mut c = tokio::process::Command::new(&self.gh);
        c.args(["attestation", "verify", "--help"]);
        crate::kill::limited(c, ASK).await.is_ok_and(|out| {
            let help = String::from_utf8_lossy(&out.stdout);
            out.status.success()
                && [
                    "--bundle",
                    "--signer-workflow",
                    "--signer-digest",
                    "--source-ref",
                    "--source-digest",
                ]
                .iter()
                .all(|flag| help.contains(flag))
        })
    }

    /// Whether the release holds the file; an error when GitHub did not say.
    pub async fn has(&self, of: &Source) -> anyhow::Result<bool> {
        let status = client(ASK)?.head(self.url(of)).send().await?.status();
        anyhow::ensure!(
            status.is_success() || status.as_u16() == 404,
            "{}: HTTP {status}",
            self.url(of)
        );
        Ok(status.is_success())
    }

    /// The file at `into`, executable, once its check passed; else no file there.
    pub async fn fetch(&self, of: &Source, into: &Path) -> Got {
        let got = self.checked(of, into).await;
        if got != Got::File {
            let _ = std::fs::remove_file(into);
        }
        got
    }

    async fn checked(&self, of: &Source, into: &Path) -> Got {
        let bytes = match self.body(&self.url(of), FETCH).await {
            Ok((200, bytes)) => bytes,
            Ok((404, _)) => return Got::Missing("the release has no file".into()),
            Ok((status, _)) => return Got::Unreached(format!("the file: HTTP {status}")),
            Err(e) => return Got::Unreached(format!("the file: {e}")),
        };
        if let Err(e) = write_program(into, &bytes) {
            return Got::Missing(format!("{}: {e}", into.display()));
        }
        let digest: String = ring::digest::digest(&ring::digest::SHA256, &bytes)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let url = format!(
            "{}/repos/{}/attestations/sha256:{digest}",
            self.api, self.slug
        );
        let answer = match self.body(&url, ASK).await {
            Ok((200, answer)) => answer,
            // The whole file arrived, and nobody attested these bytes.
            Ok((404, _)) => return Got::Bad("GitHub holds no attestation of this file".into()),
            Ok((status, _)) => return Got::Unreached(format!("the attestation: HTTP {status}")),
            Err(e) => return Got::Unreached(format!("the attestation: {e}")),
        };
        let Ok(answer) = serde_json::from_slice::<serde_json::Value>(&answer) else {
            return Got::Unreached("the attestation answer is no JSON".into());
        };
        let bundles: Vec<String> = answer["attestations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|a| a["bundle"].is_object())
            .map(|a| a["bundle"].to_string())
            .collect();
        if bundles.is_empty() {
            return Got::Missing("the attestation answer holds no bundle".into());
        }
        let file = into.with_extension("jsonl");
        if let Err(e) = std::fs::write(&file, bundles.join("\n")) {
            return Got::Missing(format!("{}: {e}", file.display()));
        }
        let mut c = tokio::process::Command::new(&self.gh);
        c.args(["attestation", "verify"])
            .arg(into)
            .arg("--bundle")
            .arg(&file)
            .args(["--repo", &self.slug])
            .args([
                "--signer-workflow",
                &format!("{}/{}", self.slug, of.workflow),
            ])
            .args(["--signer-digest", &of.commit])
            .args(["--source-ref", &of.git_ref])
            .args(["--source-digest", &of.commit])
            .arg("--deny-self-hosted-runners");
        match crate::kill::limited(c, VERIFY).await {
            Ok(out) if out.status.success() => Got::File,
            Ok(out) => {
                let said = String::from_utf8_lossy(&out.stderr);
                let refused = REFUSED.iter().any(|s| said.contains(s));
                // Short: the whole error is cut to its last 4 KiB, and its beginning says what it is.
                let said = crate::cmdline::tail_bytes(said.trim(), 1000);
                if refused {
                    Got::Bad(format!("gh attestation verify: {said}"))
                } else {
                    Got::Unreached(format!("gh could not check: {said}"))
                }
            }
            Err(e) => Got::Unreached(format!("gh attestation verify did not end: {e:#}")),
        }
    }

    async fn body(&self, url: &str, limit: Duration) -> reqwest::Result<(u16, Vec<u8>)> {
        let response = client(limit)?.get(url).send().await?;
        let status = response.status().as_u16();
        Ok((status, response.bytes().await?.to_vec()))
    }
}

fn write_program(at: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(at, bytes)?;
    std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o755))
}
