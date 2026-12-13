use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use anyhow::{Context, Result, bail};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};
use zeroize::{Zeroize, Zeroizing};

use super::{
    connection::{self, ConnectionConfig},
    keyring,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub modified_nanos: u128,
    pub length: u64,
}

pub fn configured_file_stamp() -> Result<Option<FileStamp>> {
    let Some(path) = configured_path() else {
        return Ok(None);
    };
    if !path.exists() {
        return Ok(None);
    }
    let metadata = fs::metadata(path)?;
    let modified_nanos = metadata
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .context("sync bundle has an invalid modification time")?
        .as_nanos();
    Ok(Some(FileStamp {
        modified_nanos,
        length: metadata.len(),
    }))
}

pub fn configured_path() -> Option<std::path::PathBuf> {
    super::settings::load()
        .connection_sync_path
        .map(std::path::PathBuf::from)
}

pub fn configure_sync(
    folder: &Path,
    passphrase: &str,
    connections: &[ConnectionConfig],
) -> Result<PathBuf> {
    validate_passphrase(passphrase)?;
    let _credential_guard = keyring::credential_write_lock();
    fs::create_dir_all(folder)
        .with_context(|| format!("create sync folder {}", folder.display()))?;
    let folder = folder
        .canonicalize()
        .with_context(|| format!("resolve sync folder {}", folder.display()))?;
    let path = folder.join("tabula-sync.json");
    let previous_passphrase = keyring::get_sync_passphrase()?;
    let previous_path = super::settings::load().connection_sync_path;
    if let Err(error) = keyring::set_sync_passphrase(passphrase) {
        let rollback_failures = restore_sync_state(previous_path, previous_passphrase);
        return Err(with_sync_rollback_context(
            error.context("save sync passphrase in system keychain"),
            rollback_failures,
        ));
    }
    if let Err(error) =
        super::settings::set_connection_sync_path(Some(path.to_string_lossy().into_owned()))
    {
        let rollback_failures = restore_sync_state(previous_path, previous_passphrase);
        return Err(with_sync_rollback_context(
            error.context("save sync file location"),
            rollback_failures,
        ));
    }
    match publish_configured_locked(connections) {
        Ok(true) => {}
        Ok(false) => {
            let error =
                anyhow::anyhow!("Encrypted sync is not configured after saving its location");
            let rollback_failures = restore_sync_state(previous_path, previous_passphrase);
            return Err(with_sync_rollback_context(error, rollback_failures));
        }
        Err(error) => {
            let rollback_failures = restore_sync_state(previous_path, previous_passphrase);
            return Err(with_sync_rollback_context(error, rollback_failures));
        }
    }
    Ok(path)
}

pub fn disable_sync() -> Result<()> {
    let _credential_guard = keyring::credential_write_lock();
    let previous_path = super::settings::load().connection_sync_path;
    let previous_passphrase = keyring::get_sync_passphrase()?;
    if let Err(error) = super::settings::set_connection_sync_path(None) {
        let rollback_failures = restore_sync_state(previous_path, previous_passphrase);
        return Err(with_sync_rollback_context(
            error.context("disable encrypted sync"),
            rollback_failures,
        ));
    }
    if let Err(error) = keyring::delete_sync_passphrase() {
        let rollback_failures = restore_sync_state(previous_path, previous_passphrase);
        return Err(with_sync_rollback_context(
            error.context("disable encrypted sync"),
            rollback_failures,
        ));
    }
    Ok(())
}

/// Publish while the caller already holds the credential transaction lock.
pub(crate) fn publish_configured_locked(connections: &[ConnectionConfig]) -> Result<bool> {
    let _guard = SYNC_BUNDLE_WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap();
    let Some(path) = configured_path() else {
        return Ok(false);
    };
    let Some(passphrase) = keyring::get_sync_passphrase()? else {
        return Ok(false);
    };
    let latest = connection::load_connections().unwrap_or_else(|_| connections.to_vec());
    export_connections_unlocked(&path, &latest, passphrase.as_str())?;
    Ok(true)
}

pub fn import_configured() -> Result<Option<(Vec<ConnectionConfig>, usize)>> {
    let _credential_guard = keyring::credential_write_lock();
    let Some(path) = configured_path() else {
        return Ok(None);
    };
    let Some(passphrase) = keyring::get_sync_passphrase()? else {
        return Ok(None);
    };
    if !path.exists() {
        return Ok(None);
    }
    import_connections_locked(&path, passphrase.as_str()).map(Some)
}

fn restore_sync_state(
    previous_path: Option<String>,
    previous_passphrase: Option<Zeroizing<String>>,
) -> Vec<String> {
    let mut failures = Vec::new();
    if let Err(error) = super::settings::set_connection_sync_path(previous_path) {
        failures.push(format!("sync file location: {error}"));
    }
    if let Err(error) = restore_sync_passphrase(previous_passphrase) {
        failures.push(format!("sync passphrase: {error}"));
    }
    failures
}

fn restore_sync_passphrase(previous: Option<Zeroizing<String>>) -> Result<()> {
    if let Some(previous) = previous {
        keyring::set_sync_passphrase(previous.as_str())
    } else {
        keyring::delete_sync_passphrase()
    }
}

fn with_sync_rollback_context(
    error: anyhow::Error,
    rollback_failures: Vec<String>,
) -> anyhow::Error {
    if rollback_failures.is_empty() {
        error
    } else {
        error.context(format!(
            "sync rollback also failed: {}",
            rollback_failures.join(", ")
        ))
    }
}

const FORMAT_VERSION: u8 = 1;
const ASSOCIATED_DATA: &[u8] = b"Tabula encrypted sync bundle v1";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
const MAX_DOCUMENT_SIZE: usize = 64 * 1024 * 1024;
const MAX_BUNDLE_SIZE: usize = 90 * 1024 * 1024;
// Argon2id, 64 MiB, three iterations, one lane.
const KDF_MEMORY_KIB: u32 = 65_536;
const KDF_ITERATIONS: u32 = 3;
const KDF_LANES: u32 = 1;
static SYNC_BUNDLE_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

struct SyncTempFile(PathBuf);

impl Drop for SyncTempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct EncryptedBundle {
    version: u8,
    salt: String,
    nonce: String,
    ciphertext: String,
}

#[derive(Serialize, Deserialize)]
struct SyncDocument {
    version: u8,
    connections: Vec<ConnectionConfig>,
    credentials: Vec<SyncCredential>,
}

#[derive(Serialize, Deserialize)]
struct SyncCredential {
    connection_id: String,
    kind: CredentialKind,
    secret: String,
}

struct PreviousCredential {
    connection_id: String,
    kind: CredentialKind,
    secret: Option<String>,
}

impl Drop for PreviousCredential {
    fn drop(&mut self) {
        if let Some(secret) = &mut self.secret {
            secret.zeroize();
        }
    }
}

impl Drop for SyncCredential {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum CredentialKind {
    DatabasePassword,
    SshPassword,
    SshPassphrase,
}

/// Write a portable, encrypted connection bundle suitable for a user-selected
/// Git, iCloud Drive, WebDAV-mounted, or other synced folder.
pub fn export_connections(
    path: &Path,
    connections: &[ConnectionConfig],
    passphrase: &str,
) -> Result<()> {
    let _credential_guard = keyring::credential_write_lock();
    let _guard = SYNC_BUNDLE_WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap();
    export_connections_unlocked(path, connections, passphrase)
}

fn export_connections_unlocked(
    path: &Path,
    connections: &[ConnectionConfig],
    passphrase: &str,
) -> Result<()> {
    validate_passphrase(passphrase)?;
    let mut credentials = Vec::new();
    for connection in connections.iter().filter(|item| !item.is_demo) {
        if let Some(secret) = keyring::get_password_if_present(&connection.id)
            .with_context(|| format!("read Keychain password for {}", connection.name))?
        {
            credentials.push(SyncCredential {
                connection_id: connection.id.clone(),
                kind: CredentialKind::DatabasePassword,
                secret,
            });
        }
        for (name, kind) in [
            ("password", CredentialKind::SshPassword),
            ("passphrase", CredentialKind::SshPassphrase),
        ] {
            if let Some(secret) = keyring::get_ssh_secret_if_present(&connection.id, name)
                .with_context(|| format!("read SSH {name} for {}", connection.name))?
            {
                credentials.push(SyncCredential {
                    connection_id: connection.id.clone(),
                    kind,
                    secret,
                });
            }
        }
    }
    let document = SyncDocument {
        version: FORMAT_VERSION,
        connections: connections
            .iter()
            .filter(|item| !item.is_demo)
            .cloned()
            .collect(),
        credentials,
    };
    let plaintext =
        Zeroizing::new(serde_json::to_vec(&document).context("serialize sync document")?);
    let encrypted = encrypt_document(&plaintext, passphrase)?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    if let Some(parent) = parent {
        fs::create_dir_all(parent)?;
    }
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = SyncTempFile(path.with_extension(format!(
        "tabula-sync.{}.{}.tmp",
        std::process::id(),
        nonce
    )));
    fs::write(&temporary.0, encrypted)?;
    match fs::rename(&temporary.0, path) {
        Ok(()) => Ok(()),
        Err(error) if path.exists() => {
            let backup =
                path.with_extension(format!("tabula-sync.{}.{}.bak", std::process::id(), nonce));
            fs::rename(path, &backup)
                .with_context(|| format!("preserve {} after {error}", path.display()))?;
            if let Err(replace_error) = fs::rename(&temporary.0, path) {
                return match fs::rename(&backup, path) {
                    Ok(()) => Err(replace_error).with_context(|| {
                        format!("write {}; previous bundle was restored", path.display())
                    }),
                    Err(restore_error) => Err(anyhow::anyhow!(
                        "write {} failed: {replace_error}; restoring previous bundle failed: {restore_error}; backup remains at {}",
                        path.display(),
                        backup.display()
                    )),
                };
            }
            let _ = fs::remove_file(backup);
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

/// Decrypt and merge a bundle into this device's connection list and system
/// keychain. Entries with matching IDs are updated; unrelated local entries stay.
pub fn import_connections(path: &Path, passphrase: &str) -> Result<(Vec<ConnectionConfig>, usize)> {
    let _credential_guard = keyring::credential_write_lock();
    import_connections_locked(path, passphrase)
}

fn import_connections_locked(
    path: &Path,
    passphrase: &str,
) -> Result<(Vec<ConnectionConfig>, usize)> {
    let encrypted = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let plaintext = Zeroizing::new(decrypt_document(&encrypted, passphrase)?);
    let document: SyncDocument =
        serde_json::from_slice(&plaintext).context("invalid sync document")?;
    if document.version != FORMAT_VERSION {
        bail!("Unsupported sync document version {}", document.version);
    }
    if document
        .connections
        .iter()
        .any(|item| item.id.trim().is_empty() || item.name.trim().is_empty() || item.is_demo)
    {
        bail!("Sync document contains an invalid connection entry");
    }
    let imported_ids = document
        .connections
        .iter()
        .map(|item| item.id.as_str())
        .collect::<BTreeSet<_>>();
    if imported_ids.len() != document.connections.len() {
        bail!("Sync document contains duplicate connection IDs");
    }
    if document
        .credentials
        .iter()
        .any(|credential| !imported_ids.contains(credential.connection_id.as_str()))
    {
        bail!("Sync document contains a credential for an unknown connection");
    }

    let mut previous = Vec::new();
    let mut credentials_changed = false;
    for credential in &document.credentials {
        let prior = match credential.kind {
            CredentialKind::DatabasePassword => {
                keyring::get_password_if_present(&credential.connection_id)?
            }
            CredentialKind::SshPassword => {
                keyring::get_ssh_secret_if_present(&credential.connection_id, "password")?
            }
            CredentialKind::SshPassphrase => {
                keyring::get_ssh_secret_if_present(&credential.connection_id, "passphrase")?
            }
        };
        credentials_changed |= prior.as_deref() != Some(credential.secret.as_str());
        previous.push(PreviousCredential {
            connection_id: credential.connection_id.clone(),
            kind: credential.kind,
            secret: prior,
        });
    }
    let mut applied = 0;
    for credential in &document.credentials {
        let result = match credential.kind {
            CredentialKind::DatabasePassword => {
                keyring::set_password(&credential.connection_id, &credential.secret)
            }
            CredentialKind::SshPassword => {
                keyring::set_ssh_secret(&credential.connection_id, "password", &credential.secret)
            }
            CredentialKind::SshPassphrase => {
                keyring::set_ssh_secret(&credential.connection_id, "passphrase", &credential.secret)
            }
        };
        if let Err(error) = result {
            let rollback_failures = rollback_credentials(&previous[..=applied]);
            let context = if rollback_failures.is_empty() {
                "store imported credential in system keychain".to_owned()
            } else {
                format!(
                    "store imported credential in system keychain; credential rollback also failed: {}",
                    rollback_failures.join(", ")
                )
            };
            return Err(error).context(context);
        }
        applied += 1;
    }
    let (merged, connections_changed) =
        match connection::merge_synced_connections(&document.connections) {
            Ok(merged) => merged,
            Err(error) => {
                let rollback_failures = rollback_credentials(&previous);
                let context = if rollback_failures.is_empty() {
                    "merge imported connections".to_owned()
                } else {
                    format!(
                        "merge imported connections; credential rollback also failed: {}",
                        rollback_failures.join(", ")
                    )
                };
                return Err(error).context(context);
            }
        };
    if !connections_changed && credentials_changed {
        if let Err(error) = publish_configured_locked(&merged) {
            eprintln!("Tabula encrypted sync merge publish failed: {error}");
        }
    }
    Ok((merged, document.credentials.len()))
}

fn rollback_credentials(previous: &[PreviousCredential]) -> Vec<String> {
    rollback_credentials_with(previous, |previous| {
        let id = &previous.connection_id;
        match (previous.kind, previous.secret.as_deref()) {
            (CredentialKind::DatabasePassword, Some(secret)) => keyring::set_password(id, secret),
            (CredentialKind::DatabasePassword, None) => keyring::delete_password(id),
            (CredentialKind::SshPassword, Some(secret)) => {
                keyring::set_ssh_secret(id, "password", secret)
            }
            (CredentialKind::SshPassword, None) => keyring::delete_ssh_secret(id, "password"),
            (CredentialKind::SshPassphrase, Some(secret)) => {
                keyring::set_ssh_secret(id, "passphrase", secret)
            }
            (CredentialKind::SshPassphrase, None) => keyring::delete_ssh_secret(id, "passphrase"),
        }
    })
}

fn rollback_credentials_with(
    previous: &[PreviousCredential],
    mut restore: impl FnMut(&PreviousCredential) -> Result<()>,
) -> Vec<String> {
    let mut failures = Vec::new();
    for previous in previous.iter().rev() {
        if let Err(error) = restore(previous) {
            failures.push(format!(
                "{:?} for connection {}: {error}",
                previous.kind, previous.connection_id
            ));
        }
    }
    failures
}

/// Encrypt a serialized sync document using a passphrase-derived AES-256-GCM key.
/// The returned JSON contains only KDF parameters' fixed version, random salt/nonce,
/// and authenticated ciphertext.
pub fn encrypt_document(plaintext: &[u8], passphrase: &str) -> Result<Vec<u8>> {
    validate_passphrase(passphrase)?;
    if plaintext.len() > MAX_DOCUMENT_SIZE {
        bail!("Sync document exceeds the 64 MiB limit");
    }
    let mut salt = vec![0_u8; SALT_LEN];
    let mut nonce = vec![0_u8; NONCE_LEN];
    getrandom::fill(&mut salt).context("generate sync salt")?;
    getrandom::fill(&mut nonce).context("generate sync nonce")?;
    let key = Zeroizing::new(derive_key(passphrase, &salt)?);
    let cipher = Aes256Gcm::new_from_slice(&key).context("initialize sync encryption")?;
    let nonce = Nonce::try_from(nonce.as_slice()).context("invalid sync nonce")?;
    let ciphertext = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext,
                aad: ASSOCIATED_DATA,
            },
        )
        .map_err(|_| anyhow::anyhow!("Could not encrypt sync document"))?;
    serde_json::to_vec(&EncryptedBundle {
        version: FORMAT_VERSION,
        salt: STANDARD.encode(salt),
        nonce: STANDARD.encode(nonce.as_slice()),
        ciphertext: STANDARD.encode(ciphertext),
    })
    .context("serialize encrypted sync bundle")
}

/// Authenticate and decrypt a versioned sync bundle. Malformed sizes are rejected
/// before running the memory-hard password derivation.
pub fn decrypt_document(bundle_bytes: &[u8], passphrase: &str) -> Result<Vec<u8>> {
    validate_passphrase(passphrase)?;
    if bundle_bytes.len() > MAX_BUNDLE_SIZE {
        bail!("Encrypted sync bundle exceeds the 90 MiB limit");
    }
    let bundle: EncryptedBundle =
        serde_json::from_slice(bundle_bytes).context("invalid encrypted sync bundle")?;
    if bundle.version != FORMAT_VERSION {
        bail!(
            "Unsupported encrypted sync bundle version {}",
            bundle.version
        );
    }
    let max_ciphertext_encoded = ((MAX_DOCUMENT_SIZE + 16 + 2) / 3) * 4;
    if bundle.salt.len() != 24
        || bundle.nonce.len() != 16
        || bundle.ciphertext.len() > max_ciphertext_encoded
    {
        bail!("Encrypted sync bundle has invalid field sizes");
    }
    let salt = STANDARD
        .decode(bundle.salt)
        .context("invalid sync salt encoding")?;
    let nonce_bytes = STANDARD
        .decode(bundle.nonce)
        .context("invalid sync nonce encoding")?;
    let ciphertext = STANDARD
        .decode(bundle.ciphertext)
        .context("invalid sync ciphertext encoding")?;
    if salt.len() != SALT_LEN
        || nonce_bytes.len() != NONCE_LEN
        || ciphertext.len() < 16
        || ciphertext.len() > MAX_DOCUMENT_SIZE + 16
    {
        bail!("Encrypted sync bundle has invalid field sizes");
    }
    let key = Zeroizing::new(derive_key(passphrase, &salt)?);
    let cipher = Aes256Gcm::new_from_slice(&key).context("initialize sync decryption")?;
    let nonce = Nonce::try_from(nonce_bytes.as_slice()).context("invalid sync nonce")?;
    let plaintext = cipher
        .decrypt(
            &nonce,
            Payload {
                msg: &ciphertext,
                aad: ASSOCIATED_DATA,
            },
        )
        .map_err(|_| anyhow::anyhow!("Passphrase is incorrect or the sync bundle was modified"))?;
    if plaintext.len() > MAX_DOCUMENT_SIZE {
        bail!("Decrypted sync document exceeds the 64 MiB limit");
    }
    Ok(plaintext)
}

fn validate_passphrase(passphrase: &str) -> Result<()> {
    if passphrase.chars().count() < 12 {
        bail!("Sync passphrase must contain at least 12 characters");
    }
    Ok(())
}

fn derive_key(passphrase: &str, salt: &[u8]) -> Result<Vec<u8>> {
    let params = Params::new(KDF_MEMORY_KIB, KDF_ITERATIONS, KDF_LANES, Some(KEY_LEN))
        .context("configure sync key derivation")?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = vec![0_u8; KEY_LEN];
    argon2
        .hash_password_into(passphrase.as_bytes(), salt, &mut key)
        .context("derive sync encryption key")?;
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::{
        CredentialKind, PreviousCredential, decrypt_document, encrypt_document,
        rollback_credentials_with,
    };
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    const PASSPHRASE: &str = "correct horse battery staple";

    #[test]
    fn encrypted_bundles_round_trip_and_randomize_salt_and_nonce() {
        let plaintext = br#"{"database_password":"do-not-store-in-plaintext"}"#;
        let first = encrypt_document(plaintext, PASSPHRASE).expect("encrypt sync document");
        let second = encrypt_document(plaintext, PASSPHRASE).expect("encrypt sync document again");

        assert_ne!(
            first, second,
            "each encryption should use fresh salt and nonce"
        );
        let first_json: serde_json::Value =
            serde_json::from_slice(&first).expect("parse encrypted bundle metadata");
        let second_json: serde_json::Value =
            serde_json::from_slice(&second).expect("parse second encrypted bundle metadata");
        assert_eq!(first_json["version"], 1);
        assert_ne!(first_json["salt"], second_json["salt"]);
        assert_ne!(first_json["nonce"], second_json["nonce"]);
        assert!(!String::from_utf8_lossy(&first).contains("do-not-store-in-plaintext"));
        assert_eq!(
            decrypt_document(&first, PASSPHRASE).expect("decrypt sync document"),
            plaintext
        );
    }

    #[test]
    fn encrypted_bundles_reject_wrong_passphrases_and_ciphertext_tampering() {
        let encrypted = encrypt_document(b"connection metadata and secrets", PASSPHRASE)
            .expect("encrypt sync document");
        assert!(decrypt_document(&encrypted, "wrong horse battery staple").is_err());

        let mut document: serde_json::Value =
            serde_json::from_slice(&encrypted).expect("parse encrypted bundle");
        let ciphertext = STANDARD
            .decode(document["ciphertext"].as_str().expect("ciphertext field"))
            .expect("decode ciphertext");
        let mut tampered = ciphertext;
        tampered[0] ^= 0x01;
        document["ciphertext"] = STANDARD.encode(tampered).into();
        assert!(decrypt_document(&serde_json::to_vec(&document).unwrap(), PASSPHRASE).is_err());
    }

    #[test]
    fn sync_crypto_rejects_short_passphrases_and_malformed_bundle_sizes() {
        assert!(encrypt_document(b"data", "too-short").is_err());
        assert!(decrypt_document(b"{}", "too-short").is_err());

        let malformed = serde_json::json!({
            "version": 1,
            "salt": "",
            "nonce": "",
            "ciphertext": ""
        });
        let error = decrypt_document(&serde_json::to_vec(&malformed).unwrap(), PASSPHRASE)
            .expect_err("reject invalid encrypted field sizes");
        assert!(error.to_string().contains("invalid field sizes"));
    }

    #[test]
    fn credential_rollback_attempts_every_restore_and_reports_failures() {
        let previous = ["first", "second", "third"].map(|connection_id| PreviousCredential {
            connection_id: connection_id.into(),
            kind: CredentialKind::DatabasePassword,
            secret: Some("previous-secret".into()),
        });
        let mut attempted = Vec::new();
        let failures = rollback_credentials_with(&previous, |credential| {
            attempted.push(credential.connection_id.clone());
            if credential.connection_id == "second" {
                anyhow::bail!("keychain unavailable");
            }
            Ok(())
        });

        assert_eq!(attempted, ["third", "second", "first"]);
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains("DatabasePassword for connection second"));
        assert!(failures[0].contains("keychain unavailable"));
    }
}
