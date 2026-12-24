use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::OnceLock,
};

use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use anyhow::{Context, Result, bail};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use tracing::warn;
use zeroize::{Zeroize, Zeroizing};

use super::{
    connection::{self, ConnectionConfig},
    credentials::{self, CredentialKind},
    keyring,
};
use crate::{
    i18n::tr,
    local_file::{ensure_folder, read_limited, write_limited},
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
    let metadata = path.metadata()?;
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
    ensure_folder(folder).with_context(|| format!("create sync folder {}", folder.display()))?;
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
    let _guard = SYNC_BUNDLE_WRITE_LOCK.get_or_init(|| Mutex::new(())).lock();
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

impl Drop for SyncCredential {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

/// Write a portable, encrypted connection bundle suitable for a user-selected
/// Git, iCloud Drive, WebDAV-mounted, or other synced folder.
pub fn export_connections(
    path: &Path,
    connections: &[ConnectionConfig],
    passphrase: &str,
) -> Result<()> {
    let _credential_guard = keyring::credential_write_lock();
    let _guard = SYNC_BUNDLE_WRITE_LOCK.get_or_init(|| Mutex::new(())).lock();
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
        if !connection.prompt_password
            && connection.kind.info().has_login()
            && let Some(secret) = keyring::get_password_if_present(&connection.id)
                .with_context(|| format!("read Keychain password for {}", connection.name))?
        {
            credentials.push(SyncCredential {
                connection_id: connection.id.clone(),
                kind: CredentialKind::DatabasePassword,
                secret,
            });
        }
        if connection.ssh_tunnel.is_some() {
            for (name, kind) in [
                ("password", CredentialKind::SshPassword),
                ("passphrase", CredentialKind::SshPassphrase),
            ] {
                if kind.active(connection)
                    && let Some(secret) =
                        keyring::get_ssh_secret_if_present(&connection.id, name)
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
        if CredentialKind::HttpTunnelSecret.active(connection)
            && let Some(secret) = keyring::get_tunnel_secret_if_present(&connection.id)
                .with_context(|| format!("read HTTP tunnel secret for {}", connection.name))?
        {
            credentials.push(SyncCredential {
                connection_id: connection.id.clone(),
                kind: CredentialKind::HttpTunnelSecret,
                secret,
            });
        }
        if CredentialKind::ProxyPassword.active(connection)
            && let Some(secret) = keyring::get_proxy_password_if_present(&connection.id)
                .with_context(|| format!("read proxy password for {}", connection.name))?
        {
            credentials.push(SyncCredential {
                connection_id: connection.id.clone(),
                kind: CredentialKind::ProxyPassword,
                secret,
            });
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
    write_limited(path, &encrypted, MAX_BUNDLE_SIZE as u64)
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
    let encrypted = read_limited(path, MAX_BUNDLE_SIZE as u64)?;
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
    for item in &document.connections {
        connection::validate_persistable_connection(item)?;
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

    let old = connection::load_connections()?;
    let changes = imported_changes(&document, &old)?;
    let ((merged, connections_changed), credentials_changed) =
        credentials::commit_locked(&changes, || {
            connection::merge_synced_connections(&document.connections)
        })?;
    if !connections_changed && credentials_changed && publish_configured_locked(&merged).is_err() {
        warn!("无法将合并后的凭据写入加密的连接配置包");
    }
    Ok((merged, document.credentials.len()))
}

fn imported_changes(
    document: &SyncDocument,
    existing: &[ConnectionConfig],
) -> Result<Vec<credentials::Change>> {
    anyhow::ensure!(
        document.connections.len() <= 4096 && document.credentials.len() <= 5 * 4096,
        tr("同步包中的连接或凭据过多")
    );
    let mut pending = BTreeMap::new();
    for credential in &document.credentials {
        anyhow::ensure!(
            (1..=4096).contains(&credential.secret.len())
                && !credential.secret.contains(char::from(0)),
            tr("同步凭据内容无效")
        );
        let key = (credential.connection_id.as_str(), credential.kind);
        anyhow::ensure!(
            pending
                .insert(key, SecretString::from(credential.secret.clone()))
                .is_none(),
            tr("同步包中有重复的连接凭据")
        );
    }
    let current = existing
        .iter()
        .map(|item| (item.id.as_str(), item))
        .collect::<BTreeMap<_, _>>();
    let mut changes = Vec::new();
    for next in &document.connections {
        let id = next.id.as_str();
        let password = pending.remove(&(id, CredentialKind::DatabasePassword));
        let mut secret = None;
        for slot in [CredentialKind::SshPassword, CredentialKind::SshPassphrase] {
            if let Some(value) = pending.remove(&(id, slot)) {
                anyhow::ensure!(slot.active(next), tr("同步包中的 SSH 凭据与认证方式不匹配"));
                secret = Some(value);
            }
        }
        anyhow::ensure!(
            password.is_none() || CredentialKind::DatabasePassword.active(next),
            tr("该连接不应在同步包中保存密码")
        );
        let tunnel_secret = pending.remove(&(id, CredentialKind::HttpTunnelSecret));
        anyhow::ensure!(
            tunnel_secret.is_none() || CredentialKind::HttpTunnelSecret.active(next),
            tr("同步包中的 HTTP 隧道凭据与配置不匹配")
        );
        let proxy_password = pending.remove(&(id, CredentialKind::ProxyPassword));
        anyhow::ensure!(
            proxy_password.is_none() || CredentialKind::ProxyPassword.active(next),
            tr("同步包中的代理密码与配置不匹配")
        );
        changes.extend(credentials::for_edit(
            current.get(id).copied(),
            next,
            password,
            secret,
        ));
        changes.extend(credentials::for_transport_edit(
            current.get(id).copied(),
            next,
            tunnel_secret,
            proxy_password,
        ));
    }
    anyhow::ensure!(pending.is_empty(), tr("同步包中的凭据缺少对应的连接"));
    Ok(changes)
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
    let max_ciphertext_encoded = (MAX_DOCUMENT_SIZE + 16).div_ceil(3) * 4;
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
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    use super::{decrypt_document, encrypt_document};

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
}
