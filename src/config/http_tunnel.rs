//! HTTP/HTTPS CONNECT tunnel configuration. Credentials live in the OS keyring.
use std::str::FromStr;

use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use typed_builder::TypedBuilder;
use url::Url;
use validator::Validate;

use crate::i18n::tr;

const MAX_URL_BYTES: usize = 2048;
const MAX_USERNAME_BYTES: usize = 256;
const MAX_CA_PATH_BYTES: usize = 4096;

/// Authentication scheme sent on HTTP CONNECT requests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum TunnelAuth {
    /// No `Authorization` header.
    #[default]
    None,
    /// HTTP Basic authentication (`username` + secret password in keyring).
    Basic,
    /// HTTP Bearer token authentication (secret token in keyring).
    Bearer,
}

impl TunnelAuth {
    /// Return whether this mode stores a secret in the keyring.
    pub(crate) fn has_secret(self) -> bool {
        !matches!(self, Self::None)
    }
}

impl FromStr for TunnelAuth {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "none" | "" => Ok(Self::None),
            "basic" => Ok(Self::Basic),
            "bearer" => Ok(Self::Bearer),
            _ => bail!(tr("HTTP 隧道认证方式须为 none、basic 或 bearer")),
        }
    }
}

/// Serializable HTTP/HTTPS tunnel settings (without secrets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TypedBuilder, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct HttpTunnelConfig {
    /// Endpoint URL (`http://host:port` or `https://host:port`).
    #[validate(length(min = 8, max = 2048))]
    pub(crate) url: String,
    /// Optional username used for `TunnelAuth::Basic`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[builder(default)]
    pub(crate) username: Option<String>,
    /// Authentication mode sent on the `CONNECT` request.
    #[serde(default)]
    #[builder(default)]
    pub(crate) auth: TunnelAuth,
    /// Skip TLS certificate verification when connecting to an `https://` tunnel.
    #[serde(default)]
    #[builder(default)]
    pub(crate) insecure_skip_verify: bool,
    /// Optional custom PEM CA certificate path for verifying an `https://` tunnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[builder(default)]
    pub(crate) ca_cert: Option<String>,
}

impl HttpTunnelConfig {
    /// Validate tunnel URL, authentication fields, and optional CA certificate path.
    ///
    /// # Errors
    /// Returns an error if the URL scheme/host/port is invalid, contains embedded
    /// credentials or control characters, or if authentication fields are inconsistent.
    pub(crate) fn check(&self) -> Result<Url> {
        ensure!(self.url.len() <= MAX_URL_BYTES, tr("HTTP 隧道地址过长"));
        ensure!(
            !self.url.chars().any(char::is_control),
            tr("HTTP 隧道地址不能包含控制字符")
        );
        let parsed =
            Url::parse(&self.url).map_err(|_| anyhow::anyhow!(tr("HTTP 隧道地址格式无效")))?;
        ensure!(
            matches!(parsed.scheme(), "http" | "https"),
            tr("HTTP 隧道仅支持 http:// 或 https:// 协议")
        );
        ensure!(
            parsed.host_str().is_some_and(|h| !h.is_empty()),
            tr("HTTP 隧道地址缺少主机名")
        );
        ensure!(parsed.port() != Some(0), tr("HTTP 隧道端口无效"));
        ensure!(
            parsed.username().is_empty() && parsed.password().is_none(),
            tr("HTTP 隧道地址中不能嵌入用户名或密码，请使用认证字段")
        );
        ensure!(
            parsed.fragment().is_none(),
            tr("HTTP 隧道地址不能包含 fragment")
        );
        match (self.auth, self.username.as_deref()) {
            (TunnelAuth::Basic, Some(user)) => {
                ensure!(
                    !user.is_empty()
                        && user.len() <= MAX_USERNAME_BYTES
                        && !user.chars().any(char::is_control)
                        && !user.contains(':'),
                    tr("HTTP 隧道 Basic 用户名无效或包含冒号")
                );
            }
            (TunnelAuth::Basic, None) => bail!(tr("HTTP 隧道 Basic 认证需要填写用户名")),
            (TunnelAuth::None | TunnelAuth::Bearer, Some(user)) if !user.is_empty() => {
                ensure!(
                    user.len() <= MAX_USERNAME_BYTES && !user.chars().any(char::is_control),
                    tr("HTTP 隧道用户名无效")
                );
            }
            _ => {}
        }
        if let Some(ca) = &self.ca_cert {
            ensure!(
                !ca.is_empty()
                    && ca.len() <= MAX_CA_PATH_BYTES
                    && !ca.chars().any(char::is_control),
                tr("HTTP 隧道 CA 证书路径无效")
            );
            ensure!(
                parsed.scheme() == "https",
                tr("仅 https:// 隧道支持自定义 CA 证书")
            );
        }
        Ok(parsed)
    }
}

#[cfg(test)]
mod tests {
    use super::{HttpTunnelConfig, TunnelAuth};

    #[test]
    fn test_should_validate_http_and_https_tunnel_urls() {
        let cfg = HttpTunnelConfig::builder()
            .url("https://tunnel.example.com:8443/connect".into())
            .auth(TunnelAuth::Bearer)
            .build();
        assert!(cfg.check().is_ok());

        let basic = HttpTunnelConfig::builder()
            .url("http://tunnel.example.com:8080".into())
            .auth(TunnelAuth::Basic)
            .username(Some("alice".into()))
            .build();
        assert!(basic.check().is_ok());
    }

    #[test]
    fn test_should_reject_invalid_or_credential_bearing_tunnel_urls() {
        for bad in [
            "ftp://tunnel.example.com",
            "https://user:pass@tunnel.example.com",
            "https://tunnel.example.com:0",
            "https://tunnel.example.com\r\nInjected: 1",
            "https://tunnel.example.com#frag",
        ] {
            let cfg = HttpTunnelConfig::builder().url(bad.into()).build();
            assert!(cfg.check().is_err(), "{bad}");
        }
        let missing_user = HttpTunnelConfig::builder()
            .url("https://tunnel.example.com".into())
            .auth(TunnelAuth::Basic)
            .build();
        assert!(missing_user.check().is_err());

        let colon_user = HttpTunnelConfig::builder()
            .url("https://tunnel.example.com".into())
            .auth(TunnelAuth::Basic)
            .username(Some("a:b".into()))
            .build();
        assert!(colon_user.check().is_err());

        let ca_on_http = HttpTunnelConfig::builder()
            .url("http://tunnel.example.com".into())
            .ca_cert(Some("/tmp/ca.pem".into()))
            .build();
        assert!(ca_on_http.check().is_err());
    }
}
