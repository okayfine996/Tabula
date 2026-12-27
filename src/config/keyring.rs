use std::sync::OnceLock;

use anyhow::{Context, Result};
use parking_lot::{Mutex, MutexGuard};
use secrecy::SecretString;
use zeroize::Zeroizing;

use crate::i18n::tr;

static CREDENTIAL_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

/// Serialize multi-step credential updates with their rollback and config commit.
pub(crate) fn credential_write_lock() -> MutexGuard<'static, ()> {
    CREDENTIAL_WRITE_LOCK.get_or_init(|| Mutex::new(())).lock()
}

pub fn set_password(id: &str, password: &str) -> Result<()> {
    keyring::Entry::new("Tabula", id)?.set_password(password)?;
    Ok(())
}
pub fn get_password_if_present(id: &str) -> Result<Option<String>> {
    match keyring::Entry::new("Tabula", id)?.get_password() {
        Ok(password) => Ok(Some(password)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
pub fn delete_password(id: &str) -> Result<()> {
    match keyring::Entry::new("Tabula", id)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.into()),
    }
}
pub fn set_ssh_secret(id: &str, secret_name: &str, secret: &str) -> Result<()> {
    keyring::Entry::new("Tabula SSH", &format!("{id}:{secret_name}"))?.set_password(secret)?;
    Ok(())
}
pub fn get_ssh_secret_if_present(id: &str, secret_name: &str) -> Result<Option<String>> {
    match keyring::Entry::new("Tabula SSH", &format!("{id}:{secret_name}"))?.get_password() {
        Ok(secret) => Ok(Some(secret)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
pub fn delete_ssh_secret(id: &str, secret_name: &str) -> Result<()> {
    match keyring::Entry::new("Tabula SSH", &format!("{id}:{secret_name}"))?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub fn set_tunnel_secret(id: &str, secret: &str) -> Result<()> {
    keyring::Entry::new("Tabula Tunnel", id)?.set_password(secret)?;
    Ok(())
}
pub fn get_tunnel_secret_if_present(id: &str) -> Result<Option<String>> {
    match keyring::Entry::new("Tabula Tunnel", id)?.get_password() {
        Ok(secret) => Ok(Some(secret)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
pub fn delete_tunnel_secret(id: &str) -> Result<()> {
    match keyring::Entry::new("Tabula Tunnel", id)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub fn set_proxy_password(id: &str, password: &str) -> Result<()> {
    keyring::Entry::new("Tabula Proxy", id)?.set_password(password)?;
    Ok(())
}
pub fn get_proxy_password_if_present(id: &str) -> Result<Option<String>> {
    match keyring::Entry::new("Tabula Proxy", id)?.get_password() {
        Ok(password) => Ok(Some(password)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
pub fn delete_proxy_password(id: &str) -> Result<()> {
    match keyring::Entry::new("Tabula Proxy", id)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub fn set_mail_password(account: &str, password: &str) -> Result<()> {
    keyring::Entry::new("Tabula Mail", account)?.set_password(password)?;
    Ok(())
}
pub fn get_mail_password(account: &str) -> Result<Option<SecretString>> {
    match keyring::Entry::new("Tabula Mail", account)?.get_password() {
        Ok(password) => Ok(Some(SecretString::from(password))),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
pub fn delete_mail_password(account: &str) -> Result<()> {
    match keyring::Entry::new("Tabula Mail", account)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub fn set_sync_passphrase(passphrase: &str) -> Result<()> {
    keyring::Entry::new("Tabula Sync", "connection-bundle")?.set_password(passphrase)?;
    Ok(())
}
pub fn get_sync_passphrase() -> Result<Option<Zeroizing<String>>> {
    match keyring::Entry::new("Tabula Sync", "connection-bundle")?.get_password() {
        Ok(passphrase) => Ok(Some(Zeroizing::new(passphrase))),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
pub fn delete_sync_passphrase() -> Result<()> {
    match keyring::Entry::new("Tabula Sync", "connection-bundle")?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.into()),
    }
}
pub fn set_ai_api_key(account: &str, api_key: &str) -> Result<()> {
    keyring::Entry::new("Tabula AI", account)?.set_password(api_key)?;
    Ok(())
}
pub fn get_ai_api_key(account: &str) -> Result<Option<Zeroizing<String>>> {
    match keyring::Entry::new("Tabula AI", account)?.get_password() {
        Ok(api_key) => Ok(Some(Zeroizing::new(api_key))),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error).context(tr("无法读取系统密钥库")),
    }
}
pub fn delete_ai_api_key(account: &str) -> Result<()> {
    match keyring::Entry::new("Tabula AI", account)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::credential_write_lock;

    #[test]
    fn credential_transactions_wait_for_the_previous_transaction() {
        let guard = credential_write_lock();
        let (attempted_tx, attempted_rx) = mpsc::channel();
        let (acquired_tx, acquired_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            attempted_tx.send(()).unwrap();
            let _guard = credential_write_lock();
            acquired_tx.send(()).unwrap();
        });

        attempted_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("worker should start");
        assert!(matches!(
            acquired_rx.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        drop(guard);
        acquired_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("worker should acquire the transaction lock");
        worker.join().expect("credential worker should finish");
    }
}
