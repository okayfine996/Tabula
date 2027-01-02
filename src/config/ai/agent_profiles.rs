//! Named sets of tools for Tabula Agent. A profile can only narrow the current
//! permissions. Model selection is a starting value, separate from authorization.
use std::{collections::BTreeSet, fmt};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};

use super::{AiSettings, ProfileId, ToolPermissions, ToolPolicy, settings};
use crate::{
    ai::contains_credential,
    i18n::{by_locale, tr},
};

pub(crate) const MAX_PROFILES: usize = 16;
const MAX_NAME_BYTES: usize = 160;
const MAX_NAME_CHARS: usize = 40;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Id(String);

impl Id {
    pub(crate) fn random() -> Result<Self> {
        let id = getrandom::u64().context("generate an agent profile id")?;
        Ok(Self(format!("{id:016x}")))
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Tools {
    pub(crate) structure: bool,
    pub(crate) plan: bool,
    pub(crate) query: bool,
    pub(crate) write: bool,
    pub(crate) skill: bool,
    pub(crate) plugin: bool,
}

impl Tools {
    pub(crate) fn structure_only() -> Self {
        Self {
            structure: true,
            plan: true,
            ..Self::default()
        }
    }

    /// Keep explicit overrides and the inherited fallback intact for enabled tools.
    pub(crate) fn restrict(self, mut permissions: ToolPermissions) -> ToolPermissions {
        for (enabled, rule) in [
            (self.structure, &mut permissions.structure),
            (self.plan, &mut permissions.plan),
            (self.query, &mut permissions.query),
            (self.write, &mut permissions.write),
            (self.skill, &mut permissions.skill),
            (self.plugin, &mut permissions.plugin),
        ] {
            if !enabled {
                *rule = ToolPolicy::Deny;
            }
        }
        permissions
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AgentProfile {
    pub(crate) id: Id,
    pub(crate) name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) model: Option<ProfileId>,
    pub(crate) tools: Tools,
}

impl AgentProfile {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.id.0.len() == 16 && self.id.0.bytes().all(|b| b.is_ascii_hexdigit()),
            by_locale("Agent 方案标识无效。", "Invalid Agent profile ID.")
        );
        let name = &self.name;
        ensure!(
            !name.is_empty()
                && name.len() <= MAX_NAME_BYTES
                && name.trim() == name
                && name.chars().count() <= MAX_NAME_CHARS
                && !name
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
                && !contains_credential(name),
            by_locale(
                "请输入 1 到 40 个字符的单行方案名称，避开密码和密钥。",
                "Use a single-line profile name of 1 to 40 characters without credentials."
            )
        );
        if let Some(model) = &self.model {
            ensure!(
                !model.0.is_empty()
                    && model.0.len() <= 128
                    && !model.0.chars().any(char::is_control),
                tr("此配置已被删除")
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Profiles {
    entries: Vec<AgentProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default: Option<Id>,
}

impl Profiles {
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn entries(&self) -> &[AgentProfile] {
        &self.entries
    }

    pub(crate) fn get(&self, id: &Id) -> Option<&AgentProfile> {
        self.entries.iter().find(|profile| &profile.id == id)
    }

    pub(crate) fn starting(&self) -> Option<&AgentProfile> {
        self.get(self.default.as_ref()?)
    }

    pub(super) fn remove_model(&mut self, model: &ProfileId) {
        for profile in &mut self.entries {
            if profile.model.as_ref() == Some(model) {
                profile.model = None;
            }
        }
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.entries.len() <= MAX_PROFILES,
            by_locale(
                "最多保存 16 个 Agent 方案。",
                "Save up to 16 Agent profiles."
            )
        );
        let mut ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        for entry in &self.entries {
            entry.validate()?;
            ensure!(
                ids.insert(&entry.id) && names.insert(entry.name.to_lowercase()),
                by_locale(
                    "已有同名的 Agent 方案。",
                    "This Agent profile already exists."
                )
            );
        }
        ensure!(
            self.default.is_none() || self.starting().is_some(),
            missing()
        );
        Ok(())
    }

    fn edit(&mut self, original: Option<&AgentProfile>, new: Option<&AgentProfile>) -> Result<()> {
        let id = original.or(new).map(|entry| &entry.id).context(missing())?;
        ensure!(
            self.get(id) == original && new.is_none_or(|updated| &updated.id == id),
            missing()
        );
        let mut updated = self.clone();
        if let Some(new) = new {
            if let Some(old) = updated.entries.iter_mut().find(|entry| &entry.id == id) {
                *old = new.clone();
            } else {
                updated.entries.push(new.clone());
            }
        } else {
            updated.entries.retain(|entry| &entry.id != id);
            if updated.default.as_ref() == Some(id) {
                updated.default = None;
            }
        }
        updated.validate()?;
        *self = updated;
        Ok(())
    }
}

pub(crate) fn missing() -> &'static str {
    by_locale(
        "Agent 方案已更改或删除，请重新选择。",
        "This Agent profile changed or was removed. Select it again.",
    )
}

pub(super) fn read<'de, D: Deserializer<'de>>(de: D) -> Result<Profiles, D::Error> {
    let saved = Profiles::deserialize(de)?;
    saved.validate().map_err(D::Error::custom)?;
    Ok(saved)
}

pub(crate) fn save(
    original: Option<&AgentProfile>,
    updated: Option<&AgentProfile>,
) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| {
        if let Some(model) = updated.and_then(|item| item.model.as_ref()) {
            ensure!(ai.get(model).is_some(), tr("此配置已被删除"));
        }
        ai.agent_profiles.edit(original, updated)
    })
}

pub(crate) fn set_default(choice: Option<&AgentProfile>) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| {
        if let Some(profile) = choice {
            ensure!(
                ai.agent_profiles.get(&profile.id) == Some(profile),
                missing()
            );
        }
        ai.agent_profiles.default = choice.map(|entry| entry.id.clone());
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ai::testing::local;

    fn example() -> Result<AgentProfile> {
        Ok(AgentProfile {
            id: Id::random()?,
            name: "SQL report".into(),
            model: Some(ProfileId("local".into())),
            tools: Tools::structure_only(),
        })
    }

    #[test]
    fn test_should_only_restrict_inherited_tool_permissions() {
        let rules = ToolPermissions {
            default: ToolPolicy::Confirm,
            plan: ToolPolicy::Deny,
            ..ToolPermissions::default()
        };
        let effective = Tools::structure_only().restrict(rules);
        assert_eq!(effective.default, ToolPolicy::Confirm);
        assert_eq!(effective.structure, ToolPolicy::Inherit);
        assert_eq!(effective.plan, ToolPolicy::Deny);
        assert_eq!(effective.query, ToolPolicy::Deny);
        assert_eq!(effective.write, ToolPolicy::Deny);
        assert_eq!(effective.skill, ToolPolicy::Deny);
        assert_eq!(effective.plugin, ToolPolicy::Deny);
    }

    #[test]
    fn test_should_round_trip_the_default_and_unlink_deleted_models() -> Result<()> {
        let profile = example()?;
        let mut ai = AiSettings::default();
        ai.profiles
            .push(local("local", "http://localhost:7788/v1", "mock"));
        ai.agent_profiles.edit(None, Some(&profile))?;
        ai.agent_profiles.default = Some(profile.id.clone());
        let stored = toml::to_string(&ai)?;
        let mut copy: AiSettings = toml::from_str(&stored)?;
        assert_eq!(copy.agent_profiles.starting(), Some(&profile));
        let model = profile.model.as_ref().context("model lost")?;
        copy.mark_favorite(model, true)?;
        copy.mark_favorite(model, false)?;
        assert_eq!(copy.agent_profiles.starting(), Some(&profile));
        copy.remove(model);
        let current = copy
            .agent_profiles
            .starting()
            .context("profile lost")?
            .clone();
        assert!(current.model.is_none());
        assert!(copy.agent_profiles.edit(Some(&profile), None).is_err());
        copy.agent_profiles.edit(Some(&current), None)?;
        assert!(copy.agent_profiles.starting().is_none());
        assert!(!toml::to_string(&copy)?.contains("agentProfiles"));
        Ok(())
    }

    #[test]
    fn test_should_reject_duplicate_profiles_and_malformed_settings() -> Result<()> {
        let mut profiles = Profiles::default();
        let original = example()?;
        profiles.edit(None, Some(&original))?;
        let mut second = example()?;
        second.name = original.name.to_uppercase();
        assert!(profiles.edit(None, Some(&second)).is_err());
        second.name = "bad\nlabel".into();
        assert!(profiles.edit(None, Some(&second)).is_err());
        let data = serde_json::json!({"agentProfiles": {"entries":[original, second]}});
        assert!(serde_json::from_value::<AiSettings>(data).is_err());
        let bad = serde_json::json!({"agentProfiles":{"entries":[], "default":"missing"}});
        assert!(serde_json::from_value::<AiSettings>(bad).is_err());
        Ok(())
    }
}
