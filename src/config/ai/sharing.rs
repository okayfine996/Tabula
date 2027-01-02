//! Database sharing decisions are scoped to a server, account, database and service.
//! A saved connection can be redirected. Its id alone cannot authorize a new target.
use std::collections::BTreeSet;

use anyhow::{Result, ensure};
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::{AiSettings, MAX_ALLOWED, settings, target_of};
use crate::{config::connection::ConnectionConfig, db::value::hex_bytes, i18n::tr};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Consent {
    pub(crate) connection: String,
    pub(crate) service: String,
    /// None denotes the inline assistant. Agent grants include the confirmed environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) agent: Option<String>,
    /// Permission to send chat messages alone never authorizes database access.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) minimal: bool,
    #[serde(default)]
    pub(crate) target: String,
}

impl Consent {
    /// Keep raw addresses and database names out of the settings file.
    pub(crate) fn target_key(config: &ConnectionConfig) -> String {
        let target = json!([
            config.id,
            target_of(config),
            config.database,
            config.catalog_namespace(),
            config.environment.trim(),
        ]);
        hex_bytes(&Sha256::digest(target.to_string()))
    }

    fn valid(&self) -> bool {
        let valid_text = |value: &str| value.len() <= 1024 && !value.chars().any(char::is_control);
        (!self.minimal || self.agent.is_some())
            && self.target.len() == 64
            && self.target.bytes().all(|b| b.is_ascii_hexdigit())
            && !self.service.is_empty()
            && valid_text(&self.service)
            && !self.connection.is_empty()
            && valid_text(&self.connection)
            && self.agent.as_deref().is_none_or(valid_text)
    }

    pub(crate) fn assistant(config: &ConnectionConfig, service: String) -> Self {
        Self {
            connection: config.id.clone(),
            service,
            agent: None,
            minimal: false,
            target: Self::target_key(config),
        }
    }

    pub(crate) fn chat(config: &ConnectionConfig, service: String) -> Self {
        Self {
            minimal: true,
            ..Self::agent(config, service)
        }
    }

    pub(crate) fn agent(config: &ConnectionConfig, service: String) -> Self {
        Self {
            agent: Some(config.environment.trim().to_owned()),
            ..Self::assistant(config, service)
        }
    }
}

/// Old grants cannot be tied to a specific account and database. Ask once on the next use.
pub(super) fn read<'de, D: Deserializer<'de>>(de: D) -> Result<BTreeSet<Consent>, D::Error> {
    let mut grants = BTreeSet::<Consent>::deserialize(de)?;
    grants.retain(|grant| !grant.target.is_empty());
    if grants.len() > MAX_ALLOWED || grants.iter().any(|grant| !grant.valid()) {
        return Err(D::Error::custom("invalid saved AI sharing permissions"));
    }
    Ok(grants)
}

impl AiSettings {
    pub(crate) fn grants(&self) -> &BTreeSet<Consent> {
        &self.allowed
    }

    pub(crate) fn allows(&self, consent: &Consent) -> bool {
        self.allowed.contains(consent)
    }

    /// Never silently evict grants for unrelated databases.
    fn grant(&mut self, consent: &Consent) -> Result<()> {
        ensure!(consent.valid(), tr("发送授权无效，请检查连接和服务地址"));
        ensure!(
            self.allowed.len() < MAX_ALLOWED || self.allows(consent),
            tr("发送授权已满，请在“数据共享”中撤回不再使用的授权")
        );
        self.allowed.insert(consent.clone());
        Ok(())
    }

    /// The user approved one destination. Other changes require a fresh submission.
    pub(crate) fn only_granted(&self, saved: &Self, consent: &Consent) -> bool {
        let mut expected = self.clone();
        expected.write_order = saved.write_order;
        expected.allowed.insert(consent.clone());
        saved == &expected
    }
}

pub(crate) fn allow(consent: &Consent) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| ai.grant(consent))
}

pub(crate) fn revoke(consent: &Consent) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| {
        ai.allowed.remove(consent);
        Ok(())
    })
}

pub(crate) fn reset_consent() -> Result<AiSettings> {
    settings::update_ai(&mut |ai| {
        ai.allowed.clear();
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ai::DefaultMode;

    #[test]
    fn test_should_keep_chat_grants_separate_from_permissions_to_read_schema() -> Result<()> {
        let config = ConnectionConfig::from_uri("alias", "postgres://user@localhost/shop")?;
        let service = "https://models.example";
        let mut settings = AiSettings::default();
        settings.grant(&Consent::chat(&config, service.into()))?;
        let saved = toml::to_string(&settings)?;
        let restored: AiSettings = toml::from_str(&saved)?;
        assert!(restored.allows(&Consent::chat(&config, service.into())));
        assert!(!restored.allows(&Consent::agent(&config, service.into())));
        assert!(!restored.allows(&Consent::assistant(&config, service.into())));
        Ok(())
    }

    #[test]
    fn test_should_bind_sharing_to_target_role_environment_and_service() -> Result<()> {
        let config = ConnectionConfig::from_uri("alias", "postgres://user@localhost/shop")?;
        let grant = |db: &ConnectionConfig| Consent::agent(db, "https://models.example".into());
        let mut settings = AiSettings::default();
        settings.grant(&grant(&config))?;
        assert!(!settings.allows(&Consent::assistant(
            &config,
            "https://models.example".into()
        )));
        assert!(!settings.allows(&Consent::agent(&config, "https://different.example".into())));
        let mut renamed = config.clone();
        renamed.name = "New display name".into();
        assert!(settings.allows(&grant(&renamed)));
        let mut moved = config.clone();
        moved.database = Some("other".into());
        assert!(!settings.allows(&grant(&moved)));
        let mut moved = config.clone();
        moved.username = Some("other".into());
        assert!(!settings.allows(&grant(&moved)));
        let mut moved = config.clone();
        moved.environment = "production".into();
        assert!(!settings.allows(&grant(&moved)));
        let saved = toml::to_string(&settings)?;
        assert!(!saved.contains("localhost") && !saved.contains("shop"));
        assert!(toml::from_str::<AiSettings>(&saved)?.allows(&grant(&config)));
        Ok(())
    }

    #[test]
    fn test_should_reject_invalid_grants_before_they_can_be_persisted() -> Result<()> {
        let mut settings = AiSettings::default();
        let config = ConnectionConfig::from_uri("alias", "postgres://user@localhost/shop")?;
        for service in [String::new(), "x".repeat(1025), "bad\nname".to_owned()] {
            let consent = Consent::agent(&config, service);
            assert!(settings.grant(&consent).is_err());
        }
        assert!(settings.grants().is_empty());
        Ok(())
    }

    #[test]
    fn test_should_ask_again_for_legacy_grants_and_keep_other_options() -> Result<()> {
        let settings: AiSettings = toml::from_str(
            "schemaOnly=true\n[[allowed]]\nconnection='same'\nservice='https://models.example'\nagent='dev'",
        )?;
        assert_eq!(settings.default_mode, DefaultMode::Schema);
        assert!(settings.grants().is_empty());
        Ok(())
    }
}
