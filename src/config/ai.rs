//! Saved AI models: where they are, what they are called and which one is the default.
//!
//! Keys are not part of the settings. The keychain holds one key for each service address, so two
//! configurations with the same address share it.
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::PathBuf,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

pub(crate) mod agent_profiles;
pub(crate) mod instructions;
mod preferences;
mod sharing;

pub(crate) use preferences::{
    AgentDock, AgentSound, Amount, ContentWidth, DefaultMode, InlineSchema, Preferences,
    ToolPermissions, ToolPolicy, change_preferences,
};
pub(crate) use sharing::{Consent, allow, reset_consent, revoke};

use super::{connection::ConnectionConfig, keyring, settings};
use crate::{
    ai::{Endpoint, ModelName, ModelParameters, external::Kind},
    db::value::hex_bytes,
    i18n::tr,
};

const MAX_PROFILES: usize = 20;
/// Extra simultaneous recipients for one inline request. The primary is separate.
pub const MAX_INLINE_ALTERNATIVES: usize = 2;
const MAX_NAME_CHARS: usize = 40;
const MAX_ALLOWED: usize = 1_000;
/// Every request carries their descriptions.
const MAX_SKILLS: usize = 10;
/// The address that older versions filled in before the user had chosen a service.
const LEGACY_ENDPOINT: &str = "https://api.openai.com/v1";

/// Identifies a configuration while its name changes.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProfileId(String);

impl ProfileId {
    /// # Errors
    /// Returns an error if the system has no random numbers.
    pub fn random() -> Result<Self> {
        let id = getrandom::u64().context("generate an id")?;
        Ok(Self(format!("{id:016x}")))
    }
}

impl fmt::Display for ProfileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A saved model. The values are as the user or the settings file wrote them, so that a mistake can
/// be corrected instead of being lost. [`Profile::target`] checks them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub id: ProfileId,
    pub name: String,
    pub endpoint: String,
    pub model: String,
    /// Whether to send no key. It only counts for a service on this computer.
    #[serde(default)]
    pub keyless: bool,
    /// Whether the model can see pictures. Services do not say so, so the user does.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pictures: bool,
    #[serde(default, skip_serializing_if = "ModelParameters::is_default")]
    pub(crate) parameters: ModelParameters,
}

/// A valid configuration, ready for a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub endpoint: Endpoint,
    pub model: ModelName,
    /// The account of the key, or `None` to send no key.
    pub account: Option<String>,
    pub(crate) parameters: ModelParameters,
}

impl Profile {
    /// # Errors
    /// Returns an error if the address or the model name is not valid.
    pub fn target(&self) -> Result<Target> {
        let endpoint = Endpoint::try_from(self.endpoint.as_str())?;
        self.parameters.validate(&endpoint)?;
        let account = (!self.keyless || !endpoint.is_local()).then(|| endpoint.account());
        Ok(Target {
            model: ModelName::try_from(self.model.as_str())?,
            endpoint,
            account,
            parameters: self.parameters,
        })
    }

    /// The host of the service, or the text of an address that is not valid.
    pub fn host(&self) -> String {
        Endpoint::try_from(self.endpoint.as_str())
            .map_or_else(|_| self.endpoint.clone(), |endpoint| endpoint.label())
    }

    fn account(&self) -> Option<String> {
        let endpoint = Endpoint::try_from(self.endpoint.as_str()).ok()?;
        Some(endpoint.account())
    }
}

/// Which agent starts a new conversation. Automatic preserves the choice in older settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DefaultAgent {
    #[default]
    Automatic,
    Tabula,
    External(Kind),
}

/// The saved models in the order in which they were added.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AiSettings {
    /// Assigned under the settings write lock. Late callbacks cannot roll back a newer decision.
    #[serde(skip)]
    pub(super) write_order: u64,
    #[serde(skip_serializing_if = "Preferences::is_default")]
    pub(crate) preferences: Preferences,
    #[serde(
        deserialize_with = "agent_profiles::read",
        skip_serializing_if = "agent_profiles::Profiles::is_empty"
    )]
    pub(crate) agent_profiles: agent_profiles::Profiles,
    #[serde(
        deserialize_with = "instructions::read",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub(crate) instructions: BTreeMap<instructions::Scope, instructions::Instruction>,
    #[serde(rename = "default", skip_serializing_if = "Option::is_none")]
    chosen: Option<ProfileId>,
    profiles: Vec<Profile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inline_model: Option<ProfileId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_summary_model: Option<ProfileId>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    inline_alternatives: BTreeSet<ProfileId>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    favorites: BTreeSet<ProfileId>,
    default_agent: DefaultAgent,
    #[serde(
        alias = "schemaOnly",
        deserialize_with = "DefaultMode::read",
        skip_serializing_if = "DefaultMode::is_default"
    )]
    pub(crate) default_mode: DefaultMode,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    use_modifier_to_send: bool,
    #[serde(
        alias = "openAsTab",
        deserialize_with = "AgentDock::read",
        skip_serializing_if = "AgentDock::is_default"
    )]
    pub(crate) dock: AgentDock,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    prevent_idle_sleep: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    auto_generate_thread_titles: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    notify_when_agent_waiting: bool,
    /// Whether to show every request before it is sent. It is missing until the user decides.
    #[serde(skip_serializing_if = "Option::is_none")]
    preview: Option<bool>,
    /// The connections and services for which the user has agreed to what is sent.
    #[serde(
        default,
        deserialize_with = "sharing::read",
        skip_serializing_if = "BTreeSet::is_empty"
    )]
    allowed: BTreeSet<Consent>,
    /// What the user has chosen for the agent, by the id of the connection. It stays here and not
    /// with the connection, so that an imported connection never brings its own rules.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    agent: BTreeMap<String, AgentRules>,
    /// The production connections that the agent may write to, by id, each with the target that
    /// the user has seen. Another target under the same id needs another decision.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    production_writes: BTreeMap<String, String>,
    /// The skills that the agent may read, by name, each with the digest of the text that the
    /// user has turned on.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    skills: BTreeMap<String, String>,
    /// The plugins whose tools the agent may ask for, by id, each with the digest of the tools and
    /// the access that the user has turned on.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    plugins: BTreeMap<String, String>,
    /// The agents of other vendors that are on.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    external: BTreeMap<Kind, ExternalAgent>,
}

/// An agent of another vendor that the user has turned on.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExternalAgent {
    /// Its program, if it is not in one of the usual folders.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
}

/// When the agent has to ask before it reads. Later ones are stricter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Rule {
    Allowed,
    OncePerConversation,
    EveryTime,
}

impl Rule {
    pub fn name(self) -> &'static str {
        match self {
            Self::Allowed => tr("不询问"),
            Self::OncePerConversation => tr("每个对话询问一次"),
            Self::EveryTime => tr("每次询问"),
        }
    }
}

/// The rules of one connection. A missing one follows the environment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentRules {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structure: Option<Rule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<Rule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<Rule>,
}

impl AiSettings {
    pub(crate) fn older_than(&self, other: &Self) -> bool {
        self.write_order < other.write_order
    }

    pub fn profiles(&self) -> &[Profile] {
        &self.profiles
    }

    pub fn get(&self, id: &ProfileId) -> Option<&Profile> {
        self.profiles.iter().find(|profile| profile.id == *id)
    }

    /// The model to use unless the user chooses another.
    pub fn default_profile(&self) -> Option<&Profile> {
        self.chosen
            .as_ref()
            .and_then(|id| self.get(id))
            .or(self.profiles.first())
    }

    /// An explicit inline default. An absent choice follows the global default.
    pub fn inline_model(&self) -> Option<&Profile> {
        self.inline_model.as_ref().and_then(|id| self.get(id))
    }

    /// The optional title model uses an existing profile without moving the thread to it.
    pub(crate) fn thread_summary_model(&self) -> Option<&Profile> {
        self.thread_summary_model
            .as_ref()
            .and_then(|id| self.get(id))
    }

    /// Naming a thread must never introduce a second service, route or key.
    pub(crate) fn title_target(&self, thread: Target) -> Result<Target> {
        let Some(profile) = self.thread_summary_model() else {
            return Ok(thread);
        };
        let title = profile.target()?;
        if title.endpoint == thread.endpoint && title.account == thread.account {
            Ok(title)
        } else {
            Ok(thread)
        }
    }

    pub(crate) fn choose_title(&mut self, id: Option<&ProfileId>) -> Result<()> {
        if let Some(id) = id {
            self.get(id).context(tr("此配置已被删除"))?.target()?;
        }
        self.thread_summary_model = id.cloned();
        Ok(())
    }

    /// Entries in profile order. Ignore stale references and bound edited settings files.
    pub fn inline_alternatives(&self) -> impl Iterator<Item = &Profile> {
        let primary = self.inline_model().or_else(|| self.default_profile());
        self.profiles
            .iter()
            .filter(move |p| {
                primary.is_none_or(|first| first.id != p.id)
                    && self.inline_alternatives.contains(&p.id)
            })
            .take(MAX_INLINE_ALTERNATIVES)
    }

    fn normalize_alternatives(&mut self) {
        self.inline_alternatives = self.inline_alternatives().map(|p| p.id.clone()).collect();
    }

    pub(crate) fn choose_inline(&mut self, id: Option<&ProfileId>) -> Result<()> {
        if let Some(id) = id {
            ensure!(self.get(id).is_some(), tr("此配置已被删除"));
        }
        self.inline_model = id.cloned();
        self.normalize_alternatives();
        Ok(())
    }

    pub(crate) fn compare_inline(&mut self, id: &ProfileId, enabled: bool) -> Result<()> {
        if enabled {
            self.normalize_alternatives();
            ensure!(self.get(id).is_some(), tr("此配置已被删除"));
            ensure!(
                self.inline_model()
                    .or_else(|| self.default_profile())
                    .is_none_or(|p| &p.id != id),
                tr("该模型已是行内助手的首选模型")
            );
            ensure!(
                self.inline_alternatives.contains(id)
                    || self.inline_alternatives.len() < MAX_INLINE_ALTERNATIVES,
                tr("最多可同时比较两个额外模型")
            );
            self.inline_alternatives.insert(id.clone());
        } else {
            self.inline_alternatives.remove(id);
        }
        Ok(())
    }

    pub fn favorite(&self, id: &ProfileId) -> bool {
        self.favorites.contains(id)
    }

    pub fn default_agent(&self) -> DefaultAgent {
        self.default_agent
    }

    /// Resolve only when creating a thread. Editing a default must not retarget an open thread.
    pub fn starting_external(&self) -> Option<Kind> {
        match self.default_agent {
            DefaultAgent::Automatic if self.profiles.is_empty() => {
                self.external.keys().next().copied()
            }
            DefaultAgent::External(kind) => self.external.contains_key(&kind).then_some(kind),
            DefaultAgent::Automatic | DefaultAgent::Tabula => None,
        }
    }

    /// Whether Enter inserts a newline until the user also holds Cmd or Ctrl.
    pub fn use_modifier_to_send(&self) -> bool {
        self.use_modifier_to_send
    }

    /// Whether a new native thread can request a title without an additional preview.
    pub fn auto_generate_thread_titles(&self) -> bool {
        self.preferences.enabled && self.auto_generate_thread_titles && !self.previews()
    }

    /// Whether an active Agent turn may prevent the system from idling to sleep.
    pub fn prevent_idle_sleep(&self) -> bool {
        self.prevent_idle_sleep
    }

    /// Whether to notify the user when a background thread needs attention.
    pub fn notify_when_agent_waiting(&self) -> bool {
        self.notify_when_agent_waiting
    }

    fn mark_favorite(&mut self, id: &ProfileId, favorite: bool) -> Result<()> {
        ensure!(self.get(id).is_some(), tr("此配置已删除"));
        if favorite {
            self.favorites.insert(id.clone());
        } else {
            self.favorites.remove(id);
        }
        Ok(())
    }

    /// Whether to show every request before it is sent. Versions before this choice always did, so
    /// it stays that way for their users.
    pub fn previews(&self) -> bool {
        self.preview.unwrap_or(!self.profiles.is_empty())
    }

    pub fn agent_rules(&self, connection: &str) -> AgentRules {
        self.agent.get(connection).copied().unwrap_or_default()
    }

    /// Whether the user lets the agent write to this connection although it is production.
    pub fn allows_production_writes(&self, config: &ConnectionConfig) -> bool {
        let known = self.production_writes.get(&config.id);
        known.is_some_and(|known| *known == target_of(config))
    }

    pub fn external(&self) -> &BTreeMap<Kind, ExternalAgent> {
        &self.external
    }

    pub fn plugins(&self) -> &BTreeMap<String, String> {
        &self.plugins
    }

    pub fn skills(&self) -> &BTreeMap<String, String> {
        &self.skills
    }

    /// Whether removing this configuration leaves its key without a use.
    pub fn is_last_with_key(&self, id: &ProfileId) -> bool {
        self.get(id).is_some_and(|profile| {
            let account = profile.account();
            account.is_some()
                && !self
                    .profiles
                    .iter()
                    .any(|other| other.id != *id && other.account() == account)
        })
    }

    /// Adds a configuration, or replaces the one with the same id.
    fn put(&mut self, mut profile: Profile) -> Result<()> {
        profile.name = profile.name.trim().to_owned();
        profile.endpoint = profile.endpoint.trim().to_owned();
        profile.model = profile.model.trim().to_owned();
        ensure!(!profile.name.is_empty(), tr("请填写配置名称"));
        ensure!(
            profile.name.chars().count() <= MAX_NAME_CHARS
                && !profile.name.chars().any(char::is_control),
            tr("配置名称不能超过 40 个字符")
        );
        let taken = |other: &Profile| other.id != profile.id && other.name == profile.name;
        ensure!(
            !self.profiles.iter().any(taken),
            tr("已有同名的配置，请换一个名称")
        );
        profile.target()?;
        if let Some(saved) = self.profiles.iter_mut().find(|p| p.id == profile.id) {
            *saved = profile;
        } else {
            ensure!(
                self.profiles.len() < MAX_PROFILES,
                tr("最多保存 20 套模型配置")
            );
            if self.profiles.is_empty() {
                self.preview.get_or_insert(false);
            }
            self.profiles.push(profile);
        }
        Ok(())
    }

    fn remove(&mut self, id: &ProfileId) {
        self.agent_profiles.remove_model(id);
        self.favorites.remove(id);
        self.inline_alternatives.remove(id);
        if self.inline_model.as_ref() == Some(id) {
            self.inline_model = None;
        }
        if self.thread_summary_model.as_ref() == Some(id) {
            self.thread_summary_model = None;
        }
        self.profiles.retain(|profile| profile.id != *id);
        if self.chosen.as_ref() == Some(id) {
            self.chosen = None;
        }
        self.normalize_alternatives();
    }

    fn choose(&mut self, id: &ProfileId) -> Result<()> {
        ensure!(self.get(id).is_some(), tr("此配置已被删除"));
        self.chosen = Some(id.clone());
        self.normalize_alternatives();
        Ok(())
    }
}

/// The settings of versions that saved a single model. They are read but not written.
#[derive(Debug, Deserialize)]
#[serde(default)]
pub(super) struct LegacyAi {
    ai_endpoint: String,
    ai_model: String,
    ai_keyless: bool,
}

impl Default for LegacyAi {
    fn default() -> Self {
        Self {
            ai_endpoint: LEGACY_ENDPOINT.into(),
            ai_model: String::new(),
            ai_keyless: false,
        }
    }
}

impl From<LegacyAi> for AiSettings {
    /// Reading the same file again gives the same result, because nothing is written until the
    /// user saves a setting.
    fn from(old: LegacyAi) -> Self {
        if old.ai_model.trim().is_empty() && old.ai_endpoint.trim() == LEGACY_ENDPOINT {
            return Self::default();
        }
        let id = ProfileId("migrated".into());
        let host = reqwest::Url::parse(old.ai_endpoint.trim())
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned));
        let name = host.unwrap_or_else(|| tr("AI 服务").to_owned());
        Self {
            chosen: Some(id.clone()),
            profiles: vec![Profile {
                id,
                name: name.chars().take(MAX_NAME_CHARS).collect(),
                endpoint: old.ai_endpoint,
                model: old.ai_model,
                keyless: old.ai_keyless,
                pictures: false,
                parameters: ModelParameters::default(),
            }],
            ..Self::default()
        }
    }
}

/// Where keys are kept. Tests replace the keychain.
trait KeyStore {
    fn get(&self, account: &str) -> Result<Option<Zeroizing<String>>>;
    fn set(&self, account: &str, key: &str) -> Result<()>;
    fn delete(&self, account: &str) -> Result<()>;
}

struct Keychain;

impl KeyStore for Keychain {
    fn get(&self, account: &str) -> Result<Option<Zeroizing<String>>> {
        keyring::get_ai_api_key(account)
    }
    fn set(&self, account: &str, key: &str) -> Result<()> {
        keyring::set_ai_api_key(account, key)
    }
    fn delete(&self, account: &str) -> Result<()> {
        keyring::delete_ai_api_key(account)
    }
}

/// A change of the saved list.
pub(super) type Change<'a> = dyn FnMut(&mut AiSettings) -> Result<()> + 'a;
/// Applies a change and returns the new list.
type Commit<'a> = &'a dyn Fn(&mut Change<'_>) -> Result<AiSettings>;

/// Saves a configuration and, if `key` is not empty, the key of its address. This blocks.
///
/// # Errors
/// Returns an error if a value is not valid, if a remote service has no key, or if the keychain or
/// the settings cannot be written. The old key is put back in that case.
pub fn save(profile: Profile, key: &str) -> Result<AiSettings> {
    let _guard = keyring::credential_write_lock();
    save_with(&Keychain, &settings::update_ai, profile, key)
}

fn save_with(
    keys: &dyn KeyStore,
    commit: Commit<'_>,
    mut profile: Profile,
    key: &str,
) -> Result<AiSettings> {
    let endpoint = Endpoint::try_from(profile.endpoint.as_str())?;
    profile.parameters.validate(&endpoint)?;
    let account = endpoint.account();
    let key = key.trim();
    if key.is_empty() {
        // A local service gets no key, unless this configuration already had one.
        profile.keyless &= endpoint.is_local();
        ensure!(
            profile.keyless || keys.get(&account)?.is_some(),
            tr("此地址没有单独保存的密钥，请填写 API 密钥")
        );
        return commit(&mut |ai| ai.put(profile.clone()));
    }
    profile.keyless = false;
    let previous = keys.get(&account)?;
    keys.set(&account, key)?;
    commit(&mut |ai| ai.put(profile.clone())).or_else(|error| {
        match &previous {
            Some(previous) => keys.set(&account, previous),
            None => keys.delete(&account),
        }?;
        Err(error)
    })
}

/// The key to load the models of an address with, if one is stored. This blocks.
///
/// A service on this computer rarely needs a key, so it also works without a keychain. It is asked
/// without a key then, and decides itself whether it needs one.
///
/// # Errors
/// Returns an error if the key of a remote service cannot be read.
pub fn stored_key(endpoint: &Endpoint) -> Result<Option<Zeroizing<String>>> {
    stored_key_with(&Keychain, endpoint)
}

fn stored_key_with(keys: &dyn KeyStore, endpoint: &Endpoint) -> Result<Option<Zeroizing<String>>> {
    match keys.get(&endpoint.account()) {
        Err(error) if endpoint.is_local() => {
            tracing::warn!(%error, "the keychain cannot be read");
            Ok(None)
        }
        key => key,
    }
}

/// Removes a configuration, and the key of its address if no other one uses it. This blocks.
///
/// # Errors
/// Returns an error if the settings or the keychain cannot be written.
pub fn remove(id: &ProfileId) -> Result<AiSettings> {
    let _guard = keyring::credential_write_lock();
    remove_with(&Keychain, &settings::update_ai, id)
}

fn remove_with(keys: &dyn KeyStore, commit: Commit<'_>, id: &ProfileId) -> Result<AiSettings> {
    let mut unused = None;
    let saved = commit(&mut |ai| {
        unused = ai
            .is_last_with_key(id)
            .then(|| ai.get(id))
            .flatten()
            .and_then(|profile| Some((profile.account()?, profile.keyless)));
        ai.remove(id);
        Ok(())
    })?;
    if let Some((account, keyless)) = unused {
        match keys.delete(&account) {
            // There was no key to lose.
            Err(error) if keyless => tracing::warn!(%error, "the keychain cannot be changed"),
            result => result.context(tr("配置已删除，但未能从钥匙串删除密钥"))?,
        }
    }
    Ok(saved)
}

/// Makes a configuration the default. This blocks.
///
/// # Errors
/// Returns an error if it no longer exists or the settings cannot be written.
pub fn choose_default(id: &ProfileId) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| ai.choose(id))
}

/// Override the default model for inline edits, or follow the global default again.
///
/// # Errors
/// Returns an error if the model was removed or settings cannot be written.
pub fn set_inline_model(id: Option<&ProfileId>) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| ai.choose_inline(id))
}

/// Select a same-service model for thread titles, or follow the current thread again.
pub(crate) fn set_thread_summary_model(id: Option<&ProfileId>) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| ai.choose_title(id))
}

/// Include a model in the explicitly previewed inline comparison.
///
/// # Errors
/// Returns an error for invalid choices, too many alternatives or a failed save.
pub fn set_inline_alternative(id: &ProfileId, enabled: bool) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| ai.compare_inline(id, enabled))
}

/// Updates one model in the favorites shown first by the picker.
///
/// # Errors
/// Returns an error if the profile disappeared or the settings cannot be written.
pub fn set_favorite(id: &ProfileId, favorite: bool) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| ai.mark_favorite(id, favorite))
}

/// Selects an enabled agent for new conversations.
///
/// # Errors
/// Returns an error if the agent was disabled or the settings cannot be written.
pub fn set_default_agent(agent: DefaultAgent) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| {
        if let DefaultAgent::External(kind) = agent {
            ensure!(ai.external.contains_key(&kind), tr("请先启用此外部 Agent"));
        }
        ai.default_agent = agent;
        Ok(())
    })
}

/// Set the access ceiling for a newly opened thread.
pub(crate) fn set_default_mode(mode: DefaultMode) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| {
        ai.default_mode = mode;
        Ok(())
    })
}

/// Choose how the Agent composer treats Enter in new and open conversations.
///
/// # Errors
/// Returns an error if the settings cannot be written.
pub fn set_use_modifier_to_send(enabled: bool) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| {
        ai.use_modifier_to_send = enabled;
        Ok(())
    })
}

/// Choose the placement of new Agent threads without moving existing tabs.
///
/// # Errors
/// Returns an error if the settings cannot be written.
pub(crate) fn set_dock(dock: AgentDock) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| {
        ai.dock = dock;
        Ok(())
    })
}

/// Enable or disable a naming request after the first complete native reply.
///
/// # Errors
/// Returns an error if the settings cannot be written.
pub fn set_auto_generate_thread_titles(enabled: bool) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| {
        ai.auto_generate_thread_titles = enabled;
        Ok(())
    })
}

/// Change the sleep policy for running Agent turns.
///
/// # Errors
/// Returns an error if the settings cannot be written.
pub fn set_prevent_idle_sleep(enabled: bool) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| {
        ai.prevent_idle_sleep = enabled;
        Ok(())
    })
}

/// Enable or disable generic desktop alerts from background Agent threads.
///
/// # Errors
/// Returns an error if the settings cannot be written.
pub fn set_notify_when_agent_waiting(enabled: bool) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| {
        ai.notify_when_agent_waiting = enabled;
        Ok(())
    })
}

/// Chooses whether to show every request before it is sent. This blocks.
///
/// # Errors
/// Returns an error if the settings cannot be written.
pub fn set_preview(preview: bool) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| {
        ai.preview = Some(preview);
        Ok(())
    })
}

/// Turns an agent of another vendor on, or off without one. This blocks.
///
/// # Errors
/// Returns an error if the settings cannot be written.
pub fn set_external(kind: Kind, agent: Option<ExternalAgent>) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| {
        match agent.clone() {
            Some(agent) => ai.external.insert(kind, agent),
            None => {
                if ai.default_agent == DefaultAgent::External(kind) {
                    ai.default_agent = DefaultAgent::Tabula;
                }
                ai.external.remove(&kind)
            }
        };
        Ok(())
    })
}

/// Turns the tools of a plugin on, as they are with this digest, or off. This blocks.
///
/// # Errors
/// Returns an error if the settings cannot be written.
pub fn set_plugin(id: &str, digest: Option<&str>) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| {
        match digest {
            Some(digest) => ai.plugins.insert(id.to_owned(), digest.to_owned()),
            None => ai.plugins.remove(id),
        };
        Ok(())
    })
}

/// Turns a skill on, for the text with this digest, or off. `usable` has the skills that the user
/// can see and turn off. This blocks.
///
/// # Errors
/// Returns an error if too many skills are on or the settings cannot be written.
pub fn set_skill(
    name: &str,
    digest: Option<&str>,
    usable: &BTreeSet<String>,
) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| {
        // One that is gone must not count, because the user cannot turn it off.
        ai.skills
            .retain(|own, _| own != name && usable.contains(own));
        if let Some(digest) = digest {
            ensure!(
                ai.skills.len() < MAX_SKILLS,
                tr("最多同时启用 10 项技能，请先关闭一项")
            );
            ai.skills.insert(name.to_owned(), digest.to_owned());
        }
        Ok(())
    })
}

/// Keeps what the user has chosen for the agent on a connection. Without `production`, the choice
/// about writes in production stays with the target it was made for. This blocks.
///
/// # Errors
/// Returns an error if the settings cannot be written.
pub fn set_agent(
    config: &ConnectionConfig,
    rules: AgentRules,
    production: Option<bool>,
) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| {
        if rules == AgentRules::default() {
            ai.agent.remove(&config.id);
        } else {
            ai.agent.insert(config.id.clone(), rules);
        }
        match production {
            Some(true) => {
                let target = target_of(config);
                ai.production_writes.insert(config.id.clone(), target);
            }
            Some(false) => {
                ai.production_writes.remove(&config.id);
            }
            None => {}
        }
        Ok(())
    })
}

/// Tells one server and user from another. It is a hash, so that the settings do not repeat the
/// address.
pub(crate) fn target_of(config: &ConnectionConfig) -> String {
    let target = json!([
        config.kind,
        config.host,
        config.port,
        config.username,
        config.sqlite_path,
        config.uri_options,
        config.ssh_tunnel,
        config.http_tunnel,
        config.proxy,
    ]);
    hex_bytes(&Sha256::digest(target.to_string()))
}

#[cfg(test)]
pub mod testing {
    use super::*;

    /// A configuration for a service on this computer that needs no key.
    pub fn local(name: &str, endpoint: &str, model: &str) -> Profile {
        Profile {
            id: ProfileId(name.to_owned()),
            name: name.to_owned(),
            endpoint: endpoint.to_owned(),
            model: model.to_owned(),
            keyless: true,
            pictures: false,
            parameters: ModelParameters::default(),
        }
    }

    pub fn settings(profiles: Vec<Profile>) -> AiSettings {
        AiSettings {
            profiles,
            ..AiSettings::default()
        }
    }

    impl AiSettings {
        pub fn auto_titles(mut self) -> Self {
            self.auto_generate_thread_titles = true;
            self
        }

        pub fn background_activity(mut self, enabled: bool) -> Self {
            self.prevent_idle_sleep = enabled;
            self.notify_when_agent_waiting = enabled;
            self
        }

        /// With the agreement to send the structure of a connection to a service.
        pub fn agreed(mut self, config: &ConnectionConfig, service: &str) -> Self {
            self.allowed
                .insert(Consent::assistant(config, service.to_owned()));
            self
        }

        /// With the tools of a plugin, as they are with this digest.
        pub fn with_plugin(mut self, id: &str, digest: &str) -> Self {
            self.plugins.insert(id.to_owned(), digest.to_owned());
            self
        }

        /// With a question before each request.
        pub fn previewed(mut self) -> Self {
            self.preview = Some(true);
            self
        }

        /// With the agreement for the agent in an environment.
        pub fn agreed_agent(mut self, config: &ConnectionConfig, service: &str) -> Self {
            self.allowed
                .insert(Consent::agent(config, service.to_owned()));
            self
        }
    }

    /// The same models, without a question before each request.
    pub fn quiet(profiles: Vec<Profile>) -> AiSettings {
        AiSettings {
            preview: Some(false),
            ..settings(profiles)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, collections::BTreeMap};

    use anyhow::bail;

    use super::{testing::local, *};

    #[test]
    fn test_should_use_a_title_override_only_with_the_same_service_and_credentials() -> Result<()> {
        let chat = local("chat", "http://localhost:11434/v1", "large");
        let title = local("titles", "http://localhost:11434/v1/", "small");
        let target = chat.target()?;
        let mut ai = testing::settings(vec![chat.clone(), title.clone()]);
        assert_eq!(ai.title_target(target.clone())?, target);
        ai.choose_title(Some(&title.id))?;
        let mut ai: AiSettings = toml::from_str(&toml::to_string(&ai)?)?;
        assert_eq!(ai.title_target(target.clone())?, title.target()?);
        let mut keyed = chat.clone();
        keyed.keyless = false;
        for different in [
            keyed,
            local("route", "http://localhost:11434/other", "chat"),
            local("other", "http://localhost:11311/v1", "chat"),
        ] {
            let thread = different.target()?;
            assert_eq!(ai.title_target(thread.clone())?, thread);
        }
        ai.remove(&title.id);
        assert!(ai.thread_summary_model().is_none());
        assert!(ai.choose_title(Some(&title.id)).is_err());
        assert_eq!(ai.title_target(target.clone())?, target);
        Ok(())
    }

    #[test]
    fn test_should_keep_inline_choices_separate_and_bound_recipients() -> Result<()> {
        let models = ["one", "two", "three", "four"]
            .map(|name| local(name, "http://localhost:11434/v1", name));
        let [one, two, three, four] = models.clone().map(|model| model.id);
        let mut ai = testing::settings(models.into());
        assert!(ai.inline_model().is_none());
        assert_eq!(ai.inline_alternatives().count(), 0);
        ai.choose_inline(Some(&two))?;
        assert_eq!(ai.default_profile().map(|p| &p.id), Some(&one));
        assert!(ai.compare_inline(&two, true).is_err());
        ai.compare_inline(&one, true)?;
        ai.compare_inline(&three, true)?;
        assert!(ai.compare_inline(&four, true).is_err());
        let mut ai: AiSettings = toml::from_str(&toml::to_string(&ai)?)?;
        assert_eq!(ai.inline_model().map(|p| &p.id), Some(&two));
        assert_eq!(ai.inline_alternatives().count(), 2);
        ai.choose_inline(None)?;
        assert_eq!(
            ai.inline_alternatives().map(|p| &p.id).collect::<Vec<_>>(),
            [&three]
        );
        ai.compare_inline(&four, true)?;
        ai.choose(&four)?;
        assert_eq!(
            ai.inline_alternatives().map(|p| &p.id).collect::<Vec<_>>(),
            [&three]
        );
        ai.choose_inline(Some(&two))?;
        ai.remove(&three);
        ai.remove(&two);
        assert!(ai.inline_model().is_none());
        ai.choose_inline(Some(&one))?;
        assert_eq!(ai.inline_alternatives().count(), 0);
        Ok(())
    }

    #[test]
    fn test_should_preserve_old_defaults_and_bind_favorites_to_profile_ids() -> Result<()> {
        let mut ai: AiSettings = toml::from_str("")?;
        assert!(!ai.use_modifier_to_send());
        assert_eq!(ai.dock, AgentDock::Right);
        assert!(!ai.auto_generate_thread_titles());
        assert!(!ai.notify_when_agent_waiting());
        assert!(!ai.prevent_idle_sleep());
        ai.external.insert(Kind::Codex, ExternalAgent::default());
        assert_eq!(ai.starting_external(), Some(Kind::Codex));
        let model = local("local", "http://localhost:11434/v1", "small");
        let id = model.id.clone();
        ai.put(model)?;
        assert_eq!(ai.starting_external(), None);
        ai.default_agent = DefaultAgent::External(Kind::Codex);
        ai.use_modifier_to_send = true;
        ai.dock = AgentDock::Tab;
        ai.auto_generate_thread_titles = true;
        ai.preview = Some(true);
        ai.notify_when_agent_waiting = true;
        ai.prevent_idle_sleep = true;
        ai.mark_favorite(&id, true)?;
        let mut saved: AiSettings = toml::from_str(&toml::to_string(&ai)?)?;
        assert_eq!(saved.starting_external(), Some(Kind::Codex));
        assert!(saved.use_modifier_to_send());
        assert_eq!(saved.dock, AgentDock::Tab);
        assert!(
            !saved.auto_generate_thread_titles(),
            "preview suppresses automatic requests"
        );
        saved.preview = Some(false);
        assert!(saved.auto_generate_thread_titles());
        assert!(saved.notify_when_agent_waiting());
        assert!(saved.prevent_idle_sleep());
        assert!(saved.favorite(&id));
        saved.remove(&id);
        assert!(!saved.favorite(&id));
        assert!(saved.mark_favorite(&id, true).is_err());
        Ok(())
    }

    #[derive(Default)]
    struct Keys(RefCell<BTreeMap<String, String>>);

    impl KeyStore for Keys {
        fn get(&self, account: &str) -> Result<Option<Zeroizing<String>>> {
            Ok(self.0.borrow().get(account).cloned().map(Zeroizing::new))
        }
        fn set(&self, account: &str, key: &str) -> Result<()> {
            self.0.borrow_mut().insert(account.into(), key.into());
            Ok(())
        }
        fn delete(&self, account: &str) -> Result<()> {
            self.0.borrow_mut().remove(account);
            Ok(())
        }
    }

    /// Like a Linux session without a Secret Service.
    struct NoKeychain;

    impl KeyStore for NoKeychain {
        fn get(&self, _: &str) -> Result<Option<Zeroizing<String>>> {
            anyhow::bail!("no keychain")
        }
        fn set(&self, _: &str, _: &str) -> Result<()> {
            anyhow::bail!("no keychain")
        }
        fn delete(&self, _: &str) -> Result<()> {
            anyhow::bail!("no keychain")
        }
    }

    #[test]
    fn test_should_only_allow_production_writes_for_the_same_target() -> Result<()> {
        let config = ConnectionConfig::from_uri("shop", "postgres://app@db.example:5432/shop")?;
        let mut ai = AiSettings::default();
        assert!(!ai.allows_production_writes(&config));
        ai.production_writes
            .insert(config.id.clone(), target_of(&config));
        assert!(ai.allows_production_writes(&config));
        // The name and the environment are not part of the target.
        let mut renamed = config.clone();
        renamed.name = "other".into();
        assert!(ai.allows_production_writes(&renamed));
        for uri in [
            "postgres://app@other.example:5432/shop",
            "postgres://app@db.example:5433/shop",
            "postgres://root@db.example:5432/shop",
        ] {
            let mut other = ConnectionConfig::from_uri("shop", uri)?;
            other.id.clone_from(&config.id);
            assert!(!ai.allows_production_writes(&other), "{uri}");
        }
        Ok(())
    }

    #[test]
    fn test_should_use_a_local_service_without_a_keychain() -> Result<()> {
        let stored = RefCell::new(AiSettings::default());
        let profile = testing::local("a", "http://localhost:11434/v1", "qwen");
        let local = Endpoint::try_from(profile.endpoint.as_str())?;
        assert!(stored_key_with(&NoKeychain, &local)?.is_none());
        save_with(&NoKeychain, &commit(&stored), profile.clone(), "")?;
        remove_with(&NoKeychain, &commit(&stored), &profile.id)?;
        assert!(stored.borrow().profiles().is_empty());

        let remote = Endpoint::try_from("https://example.com/v1")?;
        assert!(stored_key_with(&NoKeychain, &remote).is_err());
        Ok(())
    }

    /// Settings in memory, with the same order of steps as the file.
    fn commit(stored: &RefCell<AiSettings>) -> impl Fn(&mut Change<'_>) -> Result<AiSettings> + '_ {
        |change| {
            let mut next = stored.borrow().clone();
            change(&mut next)?;
            stored.replace(next.clone());
            Ok(next)
        }
    }

    fn remote(id: &str, model: &str) -> Profile {
        Profile {
            keyless: false,
            ..local(id, "https://example.org/v1", model)
        }
    }

    #[test]
    fn test_should_share_the_key_of_an_address_until_the_last_use() -> Result<()> {
        let (keys, stored) = (Keys::default(), RefCell::new(AiSettings::default()));
        let write = commit(&stored);
        assert!(save_with(&keys, &write, remote("a", "one"), " ").is_err());
        save_with(&keys, &write, remote("a", "one"), " first ")?;
        save_with(&keys, &write, remote("b", "two"), "")?;
        let account = Endpoint::try_from("https://example.org/v1")?.account();
        assert_eq!(
            keys.0.borrow().get(&account).map(String::as_str),
            Some("first")
        );
        remove_with(&keys, &write, &ProfileId("a".into()))?;
        assert_eq!(keys.0.borrow().len(), 1);
        let left = remove_with(&keys, &write, &ProfileId("b".into()))?;
        assert!(left.profiles().is_empty() && keys.0.borrow().is_empty());
        Ok(())
    }

    #[test]
    fn test_should_put_the_old_key_back_when_the_settings_cannot_be_saved() -> Result<()> {
        let keys = Keys::default();
        let account = Endpoint::try_from("https://example.org/v1")?.account();
        let full = |_: &mut Change<'_>| bail!("disk full");
        assert!(save_with(&keys, &full, remote("a", "one"), "new").is_err());
        assert!(keys.0.borrow().is_empty());
        keys.set(&account, "old")?;
        assert!(save_with(&keys, &full, remote("a", "one"), "new").is_err());
        assert_eq!(
            keys.0.borrow().get(&account).map(String::as_str),
            Some("old")
        );
        Ok(())
    }

    #[test]
    fn test_should_send_no_key_only_to_a_local_service() -> Result<()> {
        let (keys, stored) = (Keys::default(), RefCell::new(AiSettings::default()));
        let write = commit(&stored);
        let service = local("a", "http://localhost:11434/v1", "one");
        let saved = save_with(&keys, &write, service.clone(), "")?;
        let target = |ai: &AiSettings| ai.default_profile().context("no profile")?.target();
        assert_eq!(target(&saved)?.account, None);
        let saved = save_with(&keys, &write, service, "key")?;
        assert!(target(&saved)?.account.is_some());
        let mut moved = remote("a", "one");
        moved.keyless = true;
        assert!(moved.target()?.account.is_some());
        assert!(save_with(&keys, &write, moved, "").is_err());
        Ok(())
    }

    #[test]
    fn test_should_preview_requests_only_for_users_of_older_versions() -> Result<()> {
        let service = local("a", "http://localhost/v1", "m");
        let mut new = AiSettings::default();
        assert!(!new.previews());
        new.put(service.clone())?;
        assert!(!new.previews());
        let mut old: AiSettings =
            serde_json::from_value(serde_json::json!({ "profiles": [service] }))?;
        assert!(old.previews());
        old.put(local("b", "http://localhost/v1", "m"))?;
        assert!(old.previews());
        Ok(())
    }

    #[test]
    fn test_should_keep_names_apart_and_follow_the_default() -> Result<()> {
        let mut ai = AiSettings::default();
        let service = |id: &str| local(id, "http://localhost/v1", "m");
        ai.put(service("a"))?;
        ai.put(service("b"))?;
        assert_eq!(ai.default_profile().map(|p| p.name.as_str()), Some("a"));
        ai.choose(&ProfileId("b".into()))?;
        assert_eq!(ai.default_profile().map(|p| p.name.as_str()), Some("b"));
        let renamed = |name: &str| Profile {
            name: name.into(),
            ..service("b")
        };
        for name in ["a", "", " ", &"x".repeat(MAX_NAME_CHARS + 1)] {
            assert!(ai.put(renamed(name)).is_err(), "{name:?}");
        }
        ai.put(renamed(" c "))?;
        assert_eq!(ai.default_profile().map(|p| p.name.as_str()), Some("c"));
        ai.remove(&ProfileId("b".into()));
        assert_eq!(ai.default_profile().map(|p| p.name.as_str()), Some("a"));
        assert!(ai.choose(&ProfileId("b".into())).is_err());
        for n in 1..MAX_PROFILES {
            ai.put(service(&n.to_string()))?;
        }
        assert!(ai.put(service("more")).is_err());
        Ok(())
    }
}
