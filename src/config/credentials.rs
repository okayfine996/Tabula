//! One keychain transaction for connection edits, copies and encrypted imports.
//! Callers hold the credential write lock until both stores have committed.
use anyhow::{Context, Result, bail, ensure};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{connection::ConnectionConfig, keyring, ssh::SshAuth};
use crate::i18n::{list_separator, tf, tr};

/// The saved password of a connection.
pub(crate) fn get_database_password(
    config: &ConnectionConfig,
) -> Result<Option<Zeroizing<String>>> {
    keyring::get_password_if_present(&config.id)
        .with_context(|| {
            tf!(
                "无法从系统密钥库读取 {} 的密码",
                "Cannot read the password of {} from the system keychain",
                config.name
            )
        })
        .map(|password| password.map(Zeroizing::new))
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum CredentialKind {
    DatabasePassword,
    SshPassword,
    SshPassphrase,
    HttpTunnelSecret,
    ProxyPassword,
}

impl CredentialKind {
    fn ssh(config: &ConnectionConfig) -> Option<Self> {
        match config.ssh_tunnel.as_ref()?.auth {
            SshAuth::Agent => None,
            SshAuth::Password => Some(Self::SshPassword),
            SshAuth::Key => Some(Self::SshPassphrase),
        }
    }

    pub(super) fn active(self, config: &ConnectionConfig) -> bool {
        match self {
            Self::DatabasePassword => !config.prompt_password && config.kind.info().has_login(),
            Self::SshPassword | Self::SshPassphrase => Self::ssh(config) == Some(self),
            Self::HttpTunnelSecret => config
                .http_tunnel
                .as_ref()
                .is_some_and(|t| t.auth.has_secret()),
            Self::ProxyPassword => config.proxy.as_ref().is_some_and(|p| p.has_auth()),
        }
    }

    fn read(self, id: &str) -> Result<Option<SecretString>> {
        let value = match self {
            Self::DatabasePassword => keyring::get_password_if_present(id),
            Self::SshPassword => keyring::get_ssh_secret_if_present(id, "password"),
            Self::SshPassphrase => keyring::get_ssh_secret_if_present(id, "passphrase"),
            Self::HttpTunnelSecret => keyring::get_tunnel_secret_if_present(id),
            Self::ProxyPassword => keyring::get_proxy_password_if_present(id),
        }
        .context(tr("无法从系统密钥库读取连接凭据"))?;
        Ok(value.map(SecretString::from))
    }
}

#[derive(Debug)]
pub(crate) struct Change {
    id: String,
    kind: CredentialKind,
    secret: Option<SecretString>,
}

impl Change {
    fn new(id: &str, kind: CredentialKind, secret: Option<SecretString>) -> Self {
        Self {
            id: id.to_owned(),
            kind,
            secret,
        }
    }

    fn apply(&self) -> Result<()> {
        let id = &self.id;
        match (
            self.kind,
            self.secret.as_ref().map(ExposeSecret::expose_secret),
        ) {
            (CredentialKind::DatabasePassword, Some(value)) => keyring::set_password(id, value)
                .context(tr("无法保存数据库密码，可改用「每次输入密码」")),
            (CredentialKind::DatabasePassword, None) => keyring::delete_password(id),
            (CredentialKind::SshPassword, Some(value)) => {
                keyring::set_ssh_secret(id, "password", value)
            }
            (CredentialKind::SshPassword, None) => keyring::delete_ssh_secret(id, "password"),
            (CredentialKind::SshPassphrase, Some(value)) => {
                keyring::set_ssh_secret(id, "passphrase", value)
            }
            (CredentialKind::SshPassphrase, None) => keyring::delete_ssh_secret(id, "passphrase"),
            (CredentialKind::HttpTunnelSecret, Some(value)) => {
                keyring::set_tunnel_secret(id, value)
            }
            (CredentialKind::HttpTunnelSecret, None) => keyring::delete_tunnel_secret(id),
            (CredentialKind::ProxyPassword, Some(value)) => keyring::set_proxy_password(id, value),
            (CredentialKind::ProxyPassword, None) => keyring::delete_proxy_password(id),
        }
        .context(tr("无法更新系统密钥库"))
    }
}

pub(crate) fn for_copy(
    original_id: &str,
    config: &ConnectionConfig,
) -> Result<(Vec<Change>, bool)> {
    let mut changes = Vec::new();
    let mut copied_password = false;
    for kind in [
        CredentialKind::DatabasePassword,
        CredentialKind::SshPassword,
        CredentialKind::SshPassphrase,
        CredentialKind::HttpTunnelSecret,
        CredentialKind::ProxyPassword,
    ] {
        if kind.active(config)
            && let Some(value) = kind.read(original_id)?
        {
            changes.push(Change::new(&config.id, kind, Some(value)));
            copied_password |= kind == CredentialKind::DatabasePassword;
        }
    }
    Ok((changes, copied_password))
}

pub(crate) fn for_edit(
    old: Option<&ConnectionConfig>,
    config: &ConnectionConfig,
    password: Option<SecretString>,
    ssh_secret: Option<SecretString>,
) -> Vec<Change> {
    let mut changes = Vec::new();
    let db = CredentialKind::DatabasePassword;
    let password = password.filter(|_| db.active(config));
    if password.is_some()
        || old.is_some_and(|old| db.active(old) && (!db.active(config) || !old.same_login(config)))
    {
        changes.push(Change::new(
            &config.id,
            db,
            password.filter(|s| !s.expose_secret().is_empty()),
        ));
    }
    let active = CredentialKind::ssh(config);
    let changed = old.is_some_and(|old| old.ssh_tunnel != config.ssh_tunnel);
    if changed && old.is_some_and(|old| old.ssh_tunnel.is_some()) {
        for slot in [CredentialKind::SshPassword, CredentialKind::SshPassphrase] {
            if Some(slot) != active || ssh_secret.is_none() {
                changes.push(Change::new(&config.id, slot, None));
            }
        }
    }
    if let (Some(kind), Some(secret)) = (active, ssh_secret) {
        changes.push(Change::new(
            &config.id,
            kind,
            Some(secret).filter(|s| !s.expose_secret().is_empty()),
        ));
    }
    changes
}

pub(crate) fn for_transport_edit(
    old: Option<&ConnectionConfig>,
    config: &ConnectionConfig,
    http_tunnel_secret: Option<SecretString>,
    proxy_password: Option<SecretString>,
) -> Vec<Change> {
    let mut changes = Vec::new();
    let tunnel_active = CredentialKind::HttpTunnelSecret.active(config);
    let tunnel_changed = old.is_some_and(|o| o.http_tunnel != config.http_tunnel);
    if http_tunnel_secret.is_some()
        || (tunnel_changed && !tunnel_active)
        || (old.is_some_and(|o| CredentialKind::HttpTunnelSecret.active(o)) && !tunnel_active)
    {
        changes.push(Change::new(
            &config.id,
            CredentialKind::HttpTunnelSecret,
            tunnel_active
                .then_some(http_tunnel_secret)
                .flatten()
                .filter(|s| !s.expose_secret().is_empty()),
        ));
    }
    let proxy_active = CredentialKind::ProxyPassword.active(config);
    let proxy_changed = old.is_some_and(|o| o.proxy != config.proxy);
    if proxy_password.is_some()
        || (proxy_changed && !proxy_active)
        || (old.is_some_and(|o| CredentialKind::ProxyPassword.active(o)) && !proxy_active)
    {
        changes.push(Change::new(
            &config.id,
            CredentialKind::ProxyPassword,
            proxy_active
                .then_some(proxy_password)
                .flatten()
                .filter(|s| !s.expose_secret().is_empty()),
        ));
    }
    changes
}

pub(crate) fn commit_locked<T>(
    changes: &[Change],
    commit: impl FnOnce() -> Result<T>,
) -> Result<(T, bool)> {
    commit_with(
        changes,
        |change| change.kind.read(&change.id),
        Change::apply,
        commit,
    )
}

fn commit_with<T>(
    changes: &[Change],
    mut read: impl FnMut(&Change) -> Result<Option<SecretString>>,
    mut write: impl FnMut(&Change) -> Result<()>,
    commit: impl FnOnce() -> Result<T>,
) -> Result<(T, bool)> {
    ensure!(changes.len() <= 5 * 4096, tr("一次更新的凭据过多"));
    let mut previous = Vec::new();
    let result = (|| {
        for change in changes {
            let prior = read(change)?;
            if prior.as_ref().map(ExposeSecret::expose_secret)
                == change.secret.as_ref().map(ExposeSecret::expose_secret)
            {
                continue;
            }
            previous.push(Change::new(&change.id, change.kind, prior));
            write(change)?;
        }
        commit()
    })();
    match result {
        Ok(output) => Ok((output, !previous.is_empty())),
        Err(error) => {
            let mut errors = Vec::new();
            for old in previous.iter().rev() {
                if let Err(cause) = write(old) {
                    errors.push(format!("{:?} · {cause}", old.kind));
                }
            }
            if errors.is_empty() {
                return Err(error);
            }
            bail!(tf!(
                "{error:#}，部分凭据未能还原 · {}",
                "{error:#}. Some credentials could not be restored · {}",
                errors.join(list_separator())
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use anyhow::{Result, bail};
    use secrecy::{ExposeSecret, SecretString};

    use super::{Change, CredentialKind, commit_with, for_edit};
    use crate::config::connection::ConnectionConfig;

    #[test]
    fn test_should_preserve_only_the_matching_login_and_clear_old_tunnel_secrets() -> Result<()> {
        let input = ConnectionConfig::parse_input(
            "source".into(),
            "postgres://app:db-secret@db/data?ssh-host=jump&ssh-user=alice&ssh-auth=password&\
             ssh-password=hidden",
        )?;
        let before = input.config;
        let mut after = before.clone();
        after.name = "renamed".into();
        after.database = Some("reports".into());
        assert!(for_edit(Some(&before), &after, None, None).is_empty());
        after.username = Some("someone_else".into());
        let changes = for_edit(Some(&before), &after, None, None);
        assert_eq!(changes.len(), 1);
        assert_eq!(
            changes.first().map(|c| c.kind),
            Some(CredentialKind::DatabasePassword)
        );
        after.ssh_tunnel = None;
        let changes = for_edit(Some(&before), &after, None, None);
        assert_eq!(changes.len(), 3);
        assert!(changes.iter().all(|change| change.secret.is_none()));
        let mut after = before.clone();
        after.prompt_password = true;
        let changes = for_edit(Some(&before), &after, input.password, None);
        assert_eq!(changes.len(), 1);
        assert!(changes.iter().all(|change| change.secret.is_none()));
        Ok(())
    }

    #[test]
    fn test_should_rollback_every_credential_even_if_a_restore_fails() {
        let changes = ["first", "second", "third"].map(|id| {
            Change::new(
                id,
                CredentialKind::DatabasePassword,
                Some(SecretString::from("new")),
            )
        });
        let mut attempted = Vec::new();
        let result = commit_with(
            &changes,
            |_| Ok(Some(SecretString::from("previous-secret"))),
            |change| {
                if change
                    .secret
                    .as_ref()
                    .is_some_and(|s| s.expose_secret() == "previous-secret")
                {
                    attempted.push(change.id.clone());
                    if change.id == "second" {
                        bail!("keychain unavailable");
                    }
                }
                Ok(())
            },
            || -> Result<()> { bail!("revision changed") },
        );
        assert_eq!(attempted, ["third", "second", "first"]);
        let message = result.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(message.contains("revision changed") && message.contains("keychain unavailable"));
        assert!(!message.contains("previous-secret"));
    }

    #[test]
    fn test_should_remove_new_credentials_when_copy_fails_mid_write() {
        let changes = [
            CredentialKind::DatabasePassword,
            CredentialKind::SshPassword,
            CredentialKind::SshPassphrase,
        ]
        .map(|kind| Change::new("copy", kind, Some(SecretString::from("hidden-secret"))));
        assert!(!format!("{changes:?}").contains("hidden-secret"));
        let mut deleted = Vec::new();
        let mut committed = false;
        let result = commit_with(
            &changes,
            |_| Ok(None),
            |change| {
                if change.secret.is_none() {
                    deleted.push(change.kind);
                    if change.kind == CredentialKind::DatabasePassword {
                        bail!("cannot clear database");
                    }
                    if change.kind == CredentialKind::SshPassword {
                        bail!("cannot clear SSH");
                    }
                } else if change.kind == CredentialKind::SshPassphrase {
                    bail!("copy failed");
                }
                Ok(())
            },
            || {
                committed = true;
                Ok(())
            },
        );
        assert!(!committed);
        assert_eq!(
            deleted,
            [
                CredentialKind::SshPassphrase,
                CredentialKind::SshPassword,
                CredentialKind::DatabasePassword
            ]
        );
        let message = result.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(message.contains("cannot clear database") && message.contains("cannot clear SSH"));
    }
}
