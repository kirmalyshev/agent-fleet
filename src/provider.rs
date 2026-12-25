//! The model providers whose keys the fleet can ask about (#1694): what a key may still spend. A
//! profile pays with a key when its `env_file` holds one; which provider that is, its program says
//! (`Account::endpoint`). A new provider is a file in `src/provider/` and a line in `PROVIDERS`.

use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::event::AgentQuota;
use crate::fleet_config::Profile;
use crate::program::Program;

mod openrouter;

pub(crate) struct Provider {
    /// Its fixed address: a key is asked about there and nowhere else, and only when the profile's
    /// own endpoint is under it.
    pub site: &'static str,
    /// What answers with the key's balance, asked with the key as a bearer token.
    pub balance: &'static str,
    pub read: ReadBalance,
}

/// `(host, account, status, body, read_at)`; `None` when the answer holds no balance.
pub(crate) type ReadBalance = fn(&str, &str, u16, &str, DateTime<Utc>) -> Option<AgentQuota>;

const PROVIDERS: &[&Provider] = &[&openrouter::PROVIDER];

/// The provider `profile` is pointed at, and the `env_file` variable holding its key. `None` for
/// one the fleet does not know, so its key is never sent anywhere.
pub(crate) fn of(profile: &Profile) -> Option<(&'static Provider, String)> {
    let endpoint = Program::of(&profile.kind)?.account.endpoint?;
    let to = endpoint(&profile.args, &profile.env)?;
    let under = |p: &&&Provider| {
        let rest = to.url.strip_prefix(p.site);
        rest.is_some_and(|r| r.starts_with('/'))
    };
    let provider = PROVIDERS.iter().find(under)?;
    let held = profile.env_file.contains_key(&to.key_var);
    held.then_some((*provider, to.key_var))
}

impl Provider {
    /// One read of `key`'s balance. The error never holds the key.
    pub async fn balance_of(
        &self,
        host: &str,
        account: &str,
        key: &str,
    ) -> Result<AgentQuota, String> {
        self.balance_at(self.site, host, account, key).await
    }

    async fn balance_at(
        &self,
        base: &str,
        host: &str,
        account: &str,
        key: &str,
    ) -> Result<AgentQuota, String> {
        let why = |e: reqwest::Error| format!("{:#}", anyhow::Error::new(e));
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(why)?;
        let path = self.balance;
        let got = http
            .get(format!("{base}{path}"))
            .bearer_auth(key)
            .send()
            .await
            .map_err(why)?;
        let status = got.status().as_u16();
        let body = got.text().await.map_err(why)?;
        (self.read)(host, account, status, &body, Utc::now())
            .ok_or_else(|| format!("GET {path} answered {status} with no balance"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(toml: &str) -> Profile {
        toml::from_str(toml).unwrap()
    }

    #[test]
    fn a_key_is_asked_about_only_for_a_program_pointed_at_openrouter() {
        let claude = |url: &str| {
            profile(&format!(
                "kind = \"claude\"\nenv = {{ ANTHROPIC_BASE_URL = \"{url}\" }}\nenv_file = {{ ANTHROPIC_AUTH_TOKEN = \"~/k\" }}"
            ))
        };
        let codex = |url: &str| {
            profile(&format!(
                "kind = \"codex\"\nargs = [\"-c\", \"model_provider=or\", \"-c\", 'model_providers.or.base_url=\"{url}\"', \"-c\", \"model_providers.or.env_key=K\"]\nenv_file = {{ K = \"~/k\" }}"
            ))
        };
        let var = |p: &Profile| of(p).map(|(_, var)| var);
        let there = "https://openrouter.ai/api";
        assert_eq!(var(&claude(there)).as_deref(), Some("ANTHROPIC_AUTH_TOKEN"));
        assert_eq!(var(&codex(there)).as_deref(), Some("K"));
        for elsewhere in [
            "https://api.example.test/anthropic",
            "http://openrouter.ai/api",
            "https://openrouter.ai.example.test/api",
        ] {
            assert_eq!(var(&claude(elsewhere)), None, "{elsewhere}");
            assert_eq!(var(&codex(elsewhere)), None, "{elsewhere}");
        }
    }

    /// A local stand-in for the provider: the request is what a balance read sends, and a
    /// redirect takes the key nowhere.
    #[tokio::test]
    async fn a_balance_read_sends_the_key_to_the_one_address() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let ok = r#"{"data":{"limit":null}}"#;
            let answers = [
                format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{ok}", ok.len()),
                "HTTP/1.1 302 Found\r\nlocation: /elsewhere\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_string(),
            ];
            let mut seen = Vec::new();
            for answer in answers {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut got = vec![0; 4096];
                let n = s.read(&mut got).await.unwrap();
                seen.push(String::from_utf8_lossy(&got[..n]).to_lowercase());
                s.write_all(answer.as_bytes()).await.unwrap();
            }
            seen
        });
        let q = openrouter::PROVIDER
            .balance_at(&base, "h", "key@~/k", "invented-key")
            .await;
        assert_eq!(q.unwrap().plan.as_deref(), Some("no limit set"));
        let e = openrouter::PROVIDER
            .balance_at(&base, "h", "key@~/k", "invented-key")
            .await
            .unwrap_err();
        assert!(e.contains("302") && !e.contains("invented"), "{e}");
        let seen = server.await.unwrap();
        for request in &seen {
            assert!(request.starts_with("get /api/v1/key http/1.1"), "{request}");
            assert!(
                request.contains("authorization: bearer invented-key"),
                "{request}"
            );
        }
    }
}
