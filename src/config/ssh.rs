//! SSH settings belong to the profile. Only the active authentication method's
//! secret may travel with a connection attempt, never in the serialized profile.
use std::{collections::BTreeMap, net::IpAddr, num::NonZeroU16, str::FromStr};

use anyhow::{Context, Result, bail, ensure};
use russh::keys::ssh_key::Fingerprint;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use typed_builder::TypedBuilder;
use url::Url;
use validator::Validate;

use crate::i18n::tr;

const DEFAULT_PORT: NonZeroU16 = NonZeroU16::MIN.saturating_add(21);
const MAX_SECRET_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SshAuth {
    #[default]
    Agent,
    Password,
    #[serde(alias = "private-key", alias = "private_key")]
    Key,
}

impl SshAuth {
    pub(crate) fn keyring_slot(self) -> Option<&'static str> {
        match self {
            Self::Agent => None,
            Self::Password => Some("password"),
            Self::Key => Some("passphrase"),
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Password => "password",
            Self::Key => "key",
        }
    }
}

impl FromStr for SshAuth {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "agent" => Ok(Self::Agent),
            "password" => Ok(Self::Password),
            "key" | "private-key" | "private_key" => Ok(Self::Key),
            _ => bail!(tr("SSH 认证方式须为 agent、password 或 key")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TypedBuilder, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SshTunnelConfig {
    #[validate(length(min = 1, max = 253))]
    pub(crate) host: String,
    #[serde(default = "default_port")]
    #[builder(default = DEFAULT_PORT)]
    pub(crate) port: NonZeroU16,
    #[validate(length(min = 1, max = 256))]
    pub(crate) username: String,
    #[serde(default)]
    #[builder(default)]
    pub(crate) auth: SshAuth,
    #[serde(
        default,
        alias = "private_key",
        skip_serializing_if = "Option::is_none"
    )]
    #[builder(default)]
    pub(crate) private_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[builder(default)]
    pub(crate) fingerprint: Option<String>,
}

fn default_port() -> NonZeroU16 {
    DEFAULT_PORT
}

fn valid_host(value: &str) -> bool {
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

pub(super) fn is_ssh_option(key: &str) -> bool {
    key.get(..3)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("ssh"))
}

impl SshTunnelConfig {
    pub(crate) fn check(&self) -> Result<()> {
        ensure!(self.validate().is_ok(), tr("请填写跳板机地址和 SSH 用户名"));
        ensure!(
            self.host.len() <= 253 && valid_host(&self.host),
            tr("SSH 主机须为主机名或 IP 地址，不含端口和协议")
        );
        ensure!(
            self.username.len() <= 256
                && self.username.chars().all(|c| {
                    c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '@' | '\\' | '+' | '$')
                }),
            tr("SSH 用户名格式无效")
        );
        match (&self.private_key, self.auth) {
            (Some(path), SshAuth::Key) => ensure!(
                (1..=4096).contains(&path.len()) && !path.chars().any(char::is_control),
                tr("SSH 私钥路径无效")
            ),
            (None, SshAuth::Key) => bail!(tr("请选择 SSH 私钥文件")),
            (Some(_), _) => bail!(tr("私钥文件仅适用于 SSH 密钥认证")),
            (None, _) => (),
        }
        if let Some(value) = &self.fingerprint {
            ensure!(
                value.len() == 50
                    && value
                        .parse::<Fingerprint>()
                        .is_ok_and(|fp| fp.is_sha256() && fp.to_string() == *value),
                tr("SSH 主机指纹格式无效，请使用 SHA256: 开头的 OpenSSH 指纹")
            );
        }
        Ok(())
    }

    pub(super) fn parse(url: &Url) -> Result<(Option<Self>, Option<SecretString>)> {
        let mut fields = BTreeMap::new();
        for (name, value) in url.query_pairs().filter(|(key, _)| is_ssh_option(key)) {
            let name = name.to_ascii_lowercase();
            let key = name
                .strip_prefix("ssh-")
                .or_else(|| name.strip_prefix("ssh"))
                .unwrap_or_default();
            ensure!(
                matches!(
                    key,
                    "host"
                        | "port"
                        | "user"
                        | "auth"
                        | "key"
                        | "fingerprint"
                        | "password"
                        | "passphrase"
                ),
                tr("不支持此 SSH 参数")
            );
            ensure!(
                value.len() <= MAX_SECRET_BYTES && !value.contains(['\0', '\u{fffd}']),
                tr("SSH 参数过长或编码无效")
            );
            ensure!(
                fields.insert(key.to_owned(), value.into_owned()).is_none(),
                tr("重复的 SSH 参数")
            );
        }
        if fields.is_empty() {
            return Ok((None, None));
        }
        let mut host = fields.remove("host").context(tr("请填写 SSH 跳板机地址"))?;
        if let Some(ip) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            ensure!(
                matches!(ip.parse::<IpAddr>(), Ok(IpAddr::V6(_))),
                tr("SSH IPv6 地址无效")
            );
            host = ip.to_owned();
        }
        let port = match fields.remove("port") {
            Some(value) => {
                ensure!(
                    value.bytes().all(|b| b.is_ascii_digit()),
                    tr("SSH 端口须为 1 到 65535")
                );
                value.parse().context(tr("SSH 端口须为 1 到 65535"))?
            }
            None => DEFAULT_PORT,
        };
        let auth = fields
            .remove("auth")
            .map(|value| value.parse())
            .transpose()?
            .unwrap_or_default();
        let config = Self::builder()
            .host(host)
            .port(port)
            .username(fields.remove("user").context(tr("请填写 SSH 用户名"))?)
            .auth(auth)
            .private_key(fields.remove("key"))
            .fingerprint(fields.remove("fingerprint"))
            .build();
        config.check()?;
        let secret = auth
            .keyring_slot()
            .and_then(|key| fields.remove(key))
            .map(SecretString::from);
        ensure!(fields.is_empty(), tr("SSH 凭据与认证方式不匹配"));
        Ok((Some(config), secret))
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use secrecy::ExposeSecret;

    use super::{SshAuth, SshTunnelConfig};
    use crate::config::connection::ConnectionConfig;

    #[test]
    fn test_should_keep_mongo_options_but_redact_both_credentials() -> Result<()> {
        let input = ConnectionConfig::parse_input(
            "sample".into(),
            "mongodb://db-user:db%40pass@db/main?authSource=admin&directConnection=true&ssh-host=%\
             5B%3A%3A1%5D&ssh-port=2200&ssh-user=alice&ssh-auth=private-key&ssh-key=%2Ftmp%2Fid%\
             20key&ssh-passphrase=key%2Bsecret",
        )?;
        let profile = &input.config;
        assert_eq!(
            input.password.as_ref().map(ExposeSecret::expose_secret),
            Some("db@pass")
        );
        assert_eq!(
            input.ssh_secret.as_ref().map(ExposeSecret::expose_secret),
            Some("key+secret")
        );
        assert_eq!(
            profile.uri_options.as_deref(),
            Some("authSource=admin&directConnection=true")
        );
        let Some(tunnel) = &profile.ssh_tunnel else {
            return Err(anyhow::anyhow!("missing SSH settings"));
        };
        assert_eq!(tunnel.host, "::1");
        assert_eq!(tunnel.port.get(), 2200);
        assert_eq!(tunnel.auth, SshAuth::Key);
        assert_eq!(tunnel.private_key.as_deref(), Some("/tmp/id key"));
        for content in [
            toml::to_string(profile)?,
            serde_json::to_string(profile)?,
            format!("{input:?}"),
        ] {
            for secret in ["db@pass", "key+secret", "ssh-passphrase", "key%2Bsecret"] {
                assert!(!content.contains(secret));
            }
        }
        let restored: ConnectionConfig = toml::from_str(&toml::to_string(profile)?)?;
        assert_eq!(&restored, profile);
        Ok(())
    }

    #[test]
    fn test_should_reject_ambiguous_incomplete_and_oversize_tunnel_options() {
        let start = "postgres://u@db/data?sshhost=jump&sshuser=web&";
        for query in [
            "sshport=0",
            "sshport=65536",
            "sshport=-22",
            "sshport=abc",
            "sshport=",
            "sshauth=unexpected",
            "ssh-host=another",
            "sshUser=alice",
            "sshkey=id",
            "sshauth=key",
            "sshpassphrase=orphan",
            "sshpassword=orphan",
            "sshauth=password&sshpassword=x&ssh-password=y",
            "sshfingerprint=SHA256%3Abad",
            "sshfingerprint=MD5%3A1234",
            "sshunknown=test",
            "sshauth=private_key&sshkey=%00",
            "sshport=%FF",
            "sshauth=password&sshpassphrase=x",
        ] {
            assert!(
                ConnectionConfig::from_uri("test", &format!("{start}{query}")).is_err(),
                "{query}"
            );
        }
        for uri in [
            "postgres://db?sshuser=alice",
            "postgres://db?sshhost=host",
            "postgres://db?sshhost=host%3A22&sshuser=alice",
            "postgres://db?sshhost=bad%20host&sshuser=alice",
            "postgres://db?sshhost=host&sshuser=a%0Auser",
            "mongodb+srv://db/main?sshhost=host&sshuser=reader",
        ] {
            assert!(ConnectionConfig::from_uri("test", uri).is_err(), "{uri}");
        }
        assert!(
            ConnectionConfig::from_uri(
                "test",
                &format!("{start}sshauth=password&sshpassword={}", "好".repeat(1400))
            )
            .is_err()
        );
    }

    #[test]
    fn test_should_read_existing_private_key_profiles_and_canonical_fingerprint() -> Result<()> {
        let existing: SshTunnelConfig = toml::from_str(
            "host = 'jump'\nusername = 'alice'\nauth = 'private_key'\nprivate_key = \
             '/home/alice/.ssh/key'",
        )?;
        existing.check()?;
        assert_eq!(existing.port.get(), 22);
        assert_eq!(existing.auth, SshAuth::Key);
        let uri = format!(
            "postgres://db?sshhost=jump&sshuser=alice&sshfingerprint=SHA256%3A{}",
            "A".repeat(43)
        );
        let config = ConnectionConfig::from_uri("test", &uri)?;
        assert_eq!(
            config.ssh_tunnel.as_ref().map(|t| t.auth),
            Some(SshAuth::Agent)
        );
        Ok(())
    }
}
