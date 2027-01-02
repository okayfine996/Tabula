//! Service addresses and model names, checked once when they are read.
use std::{fmt, str::FromStr};

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use url::Host;

use crate::{db::value::hex_bytes, i18n::tr};

const MAX_ENDPOINT_BYTES: usize = 2_048;
const MAX_MODEL_BYTES: usize = 511;

/// The format of the requests and replies of a service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Provider {
    /// The chat completions format of OpenAI, which most gateways and local servers offer.
    ChatCompletions,
    /// The messages format of Anthropic.
    Anthropic,
}

/// A valid address to send chat requests to. It never contains credentials.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub(super) provider: Provider,
    pub(super) url: reqwest::Url,
}

impl Endpoint {
    /// Whether the service runs on this computer.
    pub fn is_local(&self) -> bool {
        match self.url.host() {
            Some(Host::Domain(name)) => matches!(
                name.to_ascii_lowercase().as_str(),
                "localhost" | "localhost."
            ),
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        }
    }

    /// Only opt into sampling parameters for the Chat Completions protocol.
    pub(crate) fn supports_temperature(&self) -> bool {
        self.provider == Provider::ChatCompletions
    }

    /// Whether the service counts the text of a streamed reply only when it is asked to. Ollama
    /// and other programs on this computer do so as well.
    pub(super) fn reports_usage_on_request(&self) -> bool {
        self.url.host_str() == Some("api.openai.com") || self.is_local()
    }

    /// Whether this is the service of Anthropic itself, and not another with the same format.
    pub(super) fn is_anthropic(&self) -> bool {
        self.url.host_str() == Some("api.anthropic.com")
    }

    /// The name that the key of this address is stored under.
    pub fn account(&self) -> String {
        format!(
            "api-key-{}",
            hex_bytes(&Sha256::digest(self.url.as_str().as_bytes()))
        )
    }

    /// The scheme, host and port, as shown to the user.
    pub fn label(&self) -> String {
        self.url.origin().ascii_serialization()
    }
}

impl TryFrom<&str> for Endpoint {
    type Error = anyhow::Error;

    fn try_from(base_url: &str) -> Result<Self> {
        base_url.parse()
    }
}

impl FromStr for Endpoint {
    type Err = anyhow::Error;

    fn from_str(base_url: &str) -> Result<Self> {
        ensure!(
            base_url.len() <= MAX_ENDPOINT_BYTES,
            "AI endpoint URL is too long"
        );
        let mut parsed = reqwest::Url::parse(base_url.trim()).context("invalid AI endpoint URL")?;
        let host = parsed.host().context("AI endpoint must include a host")?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            bail!("AI endpoint URL must not contain a username or password");
        }
        if parsed.fragment().is_some() {
            bail!("AI endpoint URL must not contain a fragment");
        }
        if parsed
            .query_pairs()
            .any(|(key, _)| is_credential_query_parameter(&key))
        {
            bail!(
                "AI endpoint URL must not contain API credentials; store the API Key in Keychain"
            );
        }
        let provider = if matches!(host, Host::Domain(name) if name.eq_ignore_ascii_case("api.anthropic.com"))
        {
            Provider::Anthropic
        } else {
            Provider::ChatCompletions
        };
        let suffix = match provider {
            Provider::Anthropic => "/v1/messages",
            Provider::ChatCompletions => "/chat/completions",
        };
        let path = parsed.path().trim_end_matches('/');
        if !path.ends_with(suffix) {
            if provider == Provider::Anthropic && path.ends_with("/v1") {
                parsed.set_path(&format!("{path}/messages"));
            } else {
                parsed.set_path(&format!("{path}{suffix}"));
            }
        }
        let endpoint = Self {
            provider,
            url: parsed,
        };
        let scheme = endpoint.url.scheme();
        if scheme != "https" && !(scheme == "http" && endpoint.is_local()) {
            bail!("AI endpoints must use HTTPS; HTTP is allowed only for a loopback host");
        }
        Ok(endpoint)
    }
}

/// The name of a model: not empty, at most 511 bytes, without control characters.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ModelName(String);

impl ModelName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<&str> for ModelName {
    type Error = anyhow::Error;

    fn try_from(name: &str) -> Result<Self> {
        name.parse()
    }
}

impl FromStr for ModelName {
    type Err = anyhow::Error;

    fn from_str(name: &str) -> Result<Self> {
        let name = name.trim();
        ensure!(
            !name.is_empty()
                && name.len() <= MAX_MODEL_BYTES
                && !name.chars().any(char::is_control),
            tr("请填写有效的模型名")
        );
        Ok(Self(name.to_owned()))
    }
}

impl fmt::Display for ModelName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn is_credential_query_parameter(name: &str) -> bool {
    let normalized = name.to_ascii_lowercase().replace(['-', '.'], "_");
    let normalized = normalized.trim_matches(|character| matches!(character, '[' | ']'));
    const SENSITIVE_NAMES: &[&str] = &[
        "key",
        "api_key",
        "apikey",
        "x_api_key",
        "token",
        "access_token",
        "accesstoken",
        "x_auth_token",
        "password",
        "passwd",
        "secret",
        "secretkey",
        "client_secret",
        "clientsecret",
        "credential",
        "credentials",
        "auth",
        "authorization",
        "bearer",
        "signature",
        "sig",
    ];
    SENSITIVE_NAMES.contains(&normalized)
        || normalized.split('_').any(|component| {
            matches!(
                component,
                "key"
                    | "token"
                    | "password"
                    | "passwd"
                    | "secret"
                    | "credential"
                    | "credentials"
                    | "auth"
                    | "authorization"
                    | "bearer"
                    | "signature"
                    | "sig"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_scope_is_stable_and_separate_by_address() -> Result<()> {
        let account = |url: &str| Endpoint::try_from(url).map(|e| e.account());
        let scope = account("https://example.org/api/")?;
        // Saved keys are found under this name, so it has to stay the same.
        assert_eq!(
            scope,
            "api-key-cd9b6d42a300453185c7b8d392c12d57c5cfd90c753251cc40a56ce52fbeb34e"
        );
        assert_eq!(scope, account("https://EXAMPLE.ORG/api/chat/completions")?);
        assert_ne!(scope, account("https://example.org/other")?);
        assert_ne!(scope, account("https://test.example.org/api")?);
        let long = format!("https://example.org/{}", "a".repeat(MAX_ENDPOINT_BYTES));
        for invalid in [
            "https://svc:secret@example.org/",
            "http://example.org/",
            "https://example.org/?access-token=s",
            "https://example.org/?%61pi_key=s",
            "https://example.org/v1#token",
            "http://localhost.example.org:8080",
            "http://localhost.../",
            "",
            &long,
        ] {
            assert!(Endpoint::try_from(invalid).is_err(), "{invalid}");
        }
        for local in [
            "http://localhost:8000",
            "http://127.0.0.1",
            "http://[::1]:8087",
        ] {
            assert!(Endpoint::try_from(local)?.is_local());
        }
        for (address, is_asked) in [
            ("https://api.openai.com/v1", true),
            ("http://localhost:11434/v1", true),
            ("https://example.org/v1", false),
        ] {
            let endpoint = Endpoint::try_from(address)?;
            assert_eq!(endpoint.reports_usage_on_request(), is_asked, "{address}");
        }
        assert_eq!(
            Endpoint::try_from("https://api.anthropic.com/v1")?
                .url
                .path(),
            "/v1/messages"
        );
        Ok(())
    }

    #[test]
    fn test_should_refuse_unusable_model_names() -> Result<()> {
        assert_eq!(ModelName::try_from("  a/b:c ")?.as_str(), "a/b:c");
        for name in ["", "  ", "a\nb", &"x".repeat(MAX_MODEL_BYTES + 1)] {
            assert!(ModelName::try_from(name).is_err(), "{name:?}");
        }
        Ok(())
    }
}
