//! Typed SQLx options keep the transport endpoint separate from the server
//! identity. A tunnel changes the TCP destination but never the TLS server name.
use std::{env, net::SocketAddr};

use anyhow::{Context, Result, bail, ensure};
use sqlx::{
    mysql::{MySqlConnectOptions, MySqlSslMode},
    postgres::{PgConnectOptions, PgSslMode},
};
use tokio::net::lookup_host;
use zeroize::Zeroizing;

use crate::{
    config::connection::ConnectionConfig, engine::refusal::or_refused, i18n::tr,
    local_file::read_pem,
};

#[derive(Debug, Clone, Copy)]
pub(super) struct Endpoint<'a> {
    pub(super) host: &'a str,
    pub(super) port: u16,
    pub(super) tunnel: Option<SocketAddr>,
}

type Pem = Zeroizing<Vec<u8>>;

impl Endpoint<'_> {
    /// Waits for a pool to connect, and fails early when the server refuses connections.
    pub(super) async fn or_refused<T>(
        &self,
        pool: impl Future<Output = sqlx::Result<T>>,
    ) -> Result<T> {
        // A tunnel accepts every local connection, and a path names a Unix socket.
        if self.tunnel.is_some() || self.host.starts_with('/') {
            return Ok(pool.await?);
        }
        or_refused(self.server_name(), self.port, pool).await
    }
}

struct Tls {
    mode: PgSslMode,
    ca: Option<Pem>,
    identity: Option<(Pem, Pem)>,
}

impl Tls {
    async fn load(config: &ConnectionConfig) -> Result<Self> {
        let mode = match config.ssl_mode.to_ascii_lowercase().as_str() {
            "disable" | "disabled" => PgSslMode::Disable,
            "prefer" | "preferred" | "allow" => PgSslMode::Prefer,
            "require" | "required" | "no-verify" | "insecure" => PgSslMode::Require,
            "verify-ca" | "verify_ca" => PgSslMode::VerifyCa,
            "verify-full" | "verify_identity" | "verify-identity" => PgSslMode::VerifyFull,
            _ => bail!(tr("不支持此 TLS 模式")),
        };
        ensure!(
            config.ssl_cert.is_some() == config.ssl_key.is_some(),
            tr("请同时指定 TLS 客户端证书和私钥")
        );
        ensure!(
            !matches!(mode, PgSslMode::Disable)
                || (config.ssl_ca.is_none() && config.ssl_cert.is_none()),
            tr("禁用 TLS 时无法使用证书")
        );
        let ca = match config.ssl_ca.as_deref() {
            Some(path) => Some(read_pem(path).await.context(tr("无法读取 TLS CA 证书"))?),
            None => None,
        };
        let identity = match (&config.ssl_cert, &config.ssl_key) {
            (Some(cert), Some(key)) => Some((
                read_pem(cert)
                    .await
                    .context(tr("无法读取 TLS 客户端证书"))?,
                read_pem(key).await.context(tr("无法读取 TLS 客户端私钥"))?,
            )),
            _ => None,
        };
        // Never silently ignore a CA or fall back to plaintext for a supplied identity.
        let mode = match mode {
            PgSslMode::Prefer | PgSslMode::Require if ca.is_some() => PgSslMode::VerifyCa,
            PgSslMode::Prefer if identity.is_some() => PgSslMode::Require,
            other => other,
        };
        Ok(Self { mode, ca, identity })
    }
}

impl Endpoint<'_> {
    fn server_name(&self) -> &str {
        self.host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(self.host)
    }

    pub(super) async fn postgres(
        &self,
        config: &ConnectionConfig,
        password: Option<&str>,
    ) -> Result<PgConnectOptions> {
        let tls = Tls::load(config).await?;
        let host = self.server_name();
        let mut options = PgConnectOptions::new_without_pgpass()
            .host(host)
            .port(self.tunnel.map_or(self.port, |addr| addr.port()))
            .password(password.unwrap_or_default())
            .ssl_mode(tls.mode)
            .application_name("Tabula");
        if let Some(user) = &config.username {
            options = options.username(user);
        }
        let database = config
            .database
            .as_deref()
            .unwrap_or_else(|| options.get_username())
            .to_owned();
        options = options.database(&database);
        if let Some(addr) = self.tunnel {
            options = options.hostaddr(addr.ip());
        } else if env::var_os("PGHOSTADDR").is_some() {
            // SQLx inherits PGHOSTADDR even after host() is set. A GUI profile
            // must not send credentials to an unrelated ambient peer.
            let addr = lookup_host((host, self.port))
                .await?
                .next()
                .context(tr("无法解析 PostgreSQL 主机名"))?;
            options = options.hostaddr(addr.ip());
        }
        if let Some(ca) = tls.ca {
            options = options.ssl_root_cert_from_pem(ca.to_vec());
        }
        if let Some((cert, key)) = tls.identity {
            options = options
                .ssl_client_cert_from_pem(cert.as_slice())
                .ssl_client_key_from_pem(key.as_slice());
        }
        Ok(options)
    }

    pub(super) async fn mysql(
        &self,
        config: &ConnectionConfig,
        password: Option<&str>,
    ) -> Result<MySqlConnectOptions> {
        let tls = Tls::load(config).await?;
        let mode = match tls.mode {
            PgSslMode::Disable => MySqlSslMode::Disabled,
            PgSslMode::Allow | PgSslMode::Prefer => MySqlSslMode::Preferred,
            PgSslMode::Require => MySqlSslMode::Required,
            PgSslMode::VerifyCa => MySqlSslMode::VerifyCa,
            PgSslMode::VerifyFull => MySqlSslMode::VerifyIdentity,
        };
        let host = self.server_name();
        // Keep the server's meaning of `||`, which is a logical OR by default.
        let mut options = MySqlConnectOptions::new()
            .pipes_as_concat(false)
            // PAM and LDAP accounts send the password itself. Allow that only inside TLS that the
            // connection cannot fall back from.
            .enable_cleartext_plugin(matches!(
                tls.mode,
                PgSslMode::Require | PgSslMode::VerifyCa | PgSslMode::VerifyFull
            ))
            .ssl_mode(mode)
            .password(password.unwrap_or_default());
        options = if let Some(addr) = self.tunnel {
            options
                .host(&addr.ip().to_string())
                .port(addr.port())
                .tls_sni_servername(host)
        } else {
            options.host(host).port(self.port)
        };
        if let Some(user) = &config.username {
            options = options.username(user);
        }
        if let Some(db) = &config.database {
            options = options.database(db);
        }
        if let Some(ca) = tls.ca {
            options = options.ssl_ca_from_pem(ca.to_vec());
        }
        if let Some((cert, key)) = tls.identity {
            options = options
                .ssl_client_cert_from_pem(cert.as_slice())
                .ssl_client_key_from_pem(key.as_slice());
        }
        Ok(options)
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use sqlx::{mysql::MySqlSslMode, postgres::PgSslMode};

    use super::Endpoint;
    use crate::config::connection::ConnectionConfig;

    #[tokio::test]
    async fn test_should_treat_database_name_as_data_even_when_it_contains_options() -> Result<()> {
        let endpoint = Endpoint {
            host: "internal.test",
            port: 1234,
            tunnel: Some("127.0.0.1:2345".parse()?),
        };
        let mut config = ConnectionConfig::from_uri(
            "private",
            "postgres://alice@internal.test/foo%3Fsslmode%3Ddisable%23bar?sslmode=verify-full",
        )?;
        let pg = endpoint.postgres(&config, Some("a%2Fb")).await?;
        assert_eq!(pg.get_host(), "internal.test");
        assert_eq!(pg.get_port(), 2345);
        assert_eq!(pg.get_database(), Some("foo?sslmode=disable#bar"));
        assert!(matches!(pg.get_ssl_mode(), PgSslMode::VerifyFull));
        let mysql = endpoint.mysql(&config, None).await?;
        assert_eq!(mysql.get_host(), "127.0.0.1");
        assert_eq!(mysql.get_port(), 2345);
        assert_eq!(mysql.get_database(), pg.get_database());
        assert!(matches!(mysql.get_ssl_mode(), MySqlSslMode::VerifyIdentity));
        config.ssl_cert = Some("missing-key".to_owned());
        assert!(endpoint.mysql(&config, None).await.is_err());
        assert!(endpoint.postgres(&config, None).await.is_err());
        Ok(())
    }
}
