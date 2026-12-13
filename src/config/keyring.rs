use anyhow::Result;
use std::sync::{Mutex, MutexGuard, OnceLock};
use zeroize::Zeroizing;

static CREDENTIAL_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

/// Serialize multi-step credential updates with their rollback and config commit.
pub(crate) fn credential_write_lock() -> MutexGuard<'static, ()> {
    CREDENTIAL_WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap()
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
pub fn get_ssh_secret(id: &str, secret_name: &str) -> Result<String> {
    Ok(keyring::Entry::new("Tabula SSH", &format!("{id}:{secret_name}"))?.get_password()?)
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

pub(crate) fn rollback_copied_credentials(
    id: &str,
    password_attempted: bool,
    copied_ssh: &[String],
) -> Vec<String> {
    rollback_copied_credentials_with(
        password_attempted,
        copied_ssh,
        || delete_password(id),
        |credential| delete_ssh_secret(id, credential),
    )
}

fn rollback_copied_credentials_with(
    password_attempted: bool,
    copied_ssh: &[String],
    mut delete_password: impl FnMut() -> Result<()>,
    mut delete_ssh_secret: impl FnMut(&str) -> Result<()>,
) -> Vec<String> {
    let mut failures = Vec::new();
    if password_attempted && let Err(error) = delete_password() {
        failures.push(format!("database password: {error}"));
    }
    for credential in copied_ssh {
        if let Err(error) = delete_ssh_secret(credential) {
            failures.push(format!("SSH {credential}: {error}"));
        }
    }
    failures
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
pub fn set_ai_api_key(api_key: &str) -> Result<()> {
    keyring::Entry::new("Tabula AI", "api-key")?.set_password(api_key)?;
    Ok(())
}
pub fn get_ai_api_key() -> Result<Option<Zeroizing<String>>> {
    match keyring::Entry::new("Tabula AI", "api-key")?.get_password() {
        Ok(api_key) => Ok(Some(Zeroizing::new(api_key))),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
pub fn delete_ai_api_key() -> Result<()> {
    match keyring::Entry::new("Tabula AI", "api-key")?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::{credential_write_lock, rollback_copied_credentials_with};
    use std::sync::mpsc;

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

    #[test]
    fn copied_credential_rollback_attempts_every_secret_and_reports_failures() {
        let deleted = std::cell::RefCell::new(Vec::new());
        let failures = rollback_copied_credentials_with(
            true,
            &["password".into(), "passphrase".into()],
            || {
                deleted.borrow_mut().push("database".into());
                anyhow::bail!("keychain unavailable");
            },
            |credential| {
                deleted.borrow_mut().push(credential.to_owned());
                if credential == "password" {
                    anyhow::bail!("credential unavailable");
                }
                Ok(())
            },
        );

        assert_eq!(*deleted.borrow(), ["database", "password", "passphrase"]);
        assert_eq!(failures.len(), 2);
        assert!(failures[0].contains("database password: keychain unavailable"));
        assert!(failures[1].contains("SSH password: credential unavailable"));
    }
}
