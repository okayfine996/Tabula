//! Outbound proxy configuration (HTTP CONNECT / SOCKS5).
//! Passwords are stored exclusively in the OS keyring, never in profiles.
use std::{net::IpAddr, num::NonZeroU16, str::FromStr};

use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use typed_builder::TypedBuilder;
use validator::Validate;

use crate::i18n::tr;

const MAX_HOST_BYTES: usize = 253;
const MAX_USERNAME_BYTES: usize = 256;

/// Supported outbound proxy protocols.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ProxyKind {
    /// HTTP/1.1 `CONNECT` proxy.
    Http,
    /// SOCKS5 proxy (RFC 1928 + optional RFC 1929 username/password auth).
    #[default]
    Socks5,
}

impl FromStr for ProxyKind {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "http" => Ok(Self::Http),
            "socks5" | "socks" => Ok(Self::Socks5),
            _ => bail!(tr("代理协议须为 http 或 socks5")),
        }
    }
}

/// Serializable proxy configuration (without password).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TypedBuilder, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ProxyConfig {
    /// Proxy protocol (`http` or `socks5`).
    #[serde(default)]
    #[builder(default)]
    pub(crate) kind: ProxyKind,
    /// Proxy hostname or IP literal (no scheme or port).
    #[validate(length(min = 1, max = 253))]
    pub(crate) host: String,
    /// Proxy TCP port (`1..=65535`).
    pub(crate) port: NonZeroU16,
    /// Optional proxy username; when set, password is read from the keyring.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[builder(default)]
    pub(crate) username: Option<String>,
}

fn valid_proxy_host(value: &str) -> bool {
    value.parse::<IpAddr>().is_ok()
        || value
            .strip_suffix('.')
            .unwrap_or(value)
            .split('.')
            .all(|label| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            })
}

impl ProxyConfig {
    /// Validate proxy host, port, and username constraints.
    ///
    /// # Errors
    /// Returns an error if the host contains protocol/port/control characters or
    /// the username exceeds length bounds or contains invalid characters.
    pub(crate) fn check(&self) -> Result<()> {
        ensure!(self.validate().is_ok(), tr("请填写有效的代理地址"));
        ensure!(
            self.host.len() <= MAX_HOST_BYTES && valid_proxy_host(&self.host),
            tr("代理主机须为主机名或 IP 地址，不含协议和端口")
        );
        if let Some(user) = &self.username {
            ensure!(
                !user.is_empty()
                    && user.len() <= MAX_USERNAME_BYTES
                    && !user.chars().any(char::is_control),
                tr("代理用户名无效")
            );
            if self.kind == ProxyKind::Http {
                ensure!(!user.contains(':'), tr("HTTP 代理用户名不能包含冒号"));
            }
        }
        Ok(())
    }

    /// Return whether a keyring password slot should be maintained for this proxy.
    pub(crate) fn has_auth(&self) -> bool {
        self.username.as_deref().is_some_and(|u| !u.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU16;

    use super::{ProxyConfig, ProxyKind};

    #[test]
    fn test_should_validate_socks5_and_http_proxy_configs() -> anyhow::Result<()> {
        let port = NonZeroU16::new(1080).ok_or_else(|| anyhow::anyhow!("bad port"))?;
        let socks = ProxyConfig::builder()
            .kind(ProxyKind::Socks5)
            .host("127.0.0.1".into())
            .port(port)
            .username(Some("alice".into()))
            .build();
        socks.check()?;
        assert!(socks.has_auth());

        let ipv6 = ProxyConfig::builder()
            .kind(ProxyKind::Http)
            .host("::1".into())
            .port(port)
            .build();
        ipv6.check()?;
        assert!(!ipv6.has_auth());
        Ok(())
    }

    #[test]
    fn test_should_reject_invalid_proxy_hosts_and_usernames() -> anyhow::Result<()> {
        let port = NonZeroU16::new(8080).ok_or_else(|| anyhow::anyhow!("bad port"))?;
        for host in ["http://proxy", "proxy:8080", "bad host", "", "-invalid"] {
            let cfg = ProxyConfig::builder().host(host.into()).port(port).build();
            assert!(cfg.check().is_err(), "{host}");
        }
        let colon = ProxyConfig::builder()
            .kind(ProxyKind::Http)
            .host("proxy.local".into())
            .port(port)
            .username(Some("a:b".into()))
            .build();
        assert!(colon.check().is_err());
        Ok(())
    }
}
