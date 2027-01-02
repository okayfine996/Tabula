//! Behavior shared by the database agent, the SQL assistant and their settings pages.
//! A preference can reduce an operational limit. It can never grant access to a connection.
use anyhow::{Result, ensure};
use serde::{Deserialize, Deserializer, Serialize};

use super::{AiSettings, settings};
use crate::i18n::tf;

/// An integer choice validated when loading a settings file or accepting it from the UI.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "u8")]
pub(crate) struct Amount<const MIN: u8, const MAX: u8>(u8);

impl<const MIN: u8, const MAX: u8> TryFrom<u8> for Amount<MIN, MAX> {
    type Error = anyhow::Error;

    fn try_from(value: u8) -> Result<Self> {
        ensure!(
            (MIN..=MAX).contains(&value),
            tf!(
                "此项需要 {MIN} 至 {MAX} 之间的整数",
                "Use a whole number between {MIN} and {MAX}"
            )
        );
        Ok(Self(value))
    }
}

impl<const MIN: u8, const MAX: u8> Amount<MIN, MAX> {
    pub(crate) fn get(self) -> u8 {
        self.0
    }
}

/// New threads may start with less access than the connection would ordinarily offer.
/// Write and Bypass are deliberately absent. They require an explicit choice in the thread.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum DefaultMode {
    #[default]
    Connection,
    Schema,
    Minimal,
}

impl DefaultMode {
    pub(super) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Migrate the older schemaOnly checkbox without expanding any existing permission.
    pub(super) fn read<'de, D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Saved {
            Mode(DefaultMode),
            SchemaOnly(bool),
        }
        Ok(match Saved::deserialize(de)? {
            Saved::Mode(mode) => mode,
            Saved::SchemaOnly(true) => Self::Schema,
            Saved::SchemaOnly(false) => Self::Connection,
        })
    }
}

/// Opening a thread never moves the user's existing panes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum AgentDock {
    Left,
    #[default]
    Right,
    Bottom,
    Tab,
}

impl AgentDock {
    pub(super) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Older settings used a single openAsTab boolean.
    pub(super) fn read<'de, D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Saved {
            Location(AgentDock),
            OpenAsTab(bool),
        }
        Ok(match Saved::deserialize(de)? {
            Saved::Location(dock) => dock,
            Saved::OpenAsTab(true) => Self::Tab,
            Saved::OpenAsTab(false) => Self::default(),
        })
    }
}

/// Play the system alert only on transitions to a decision or the end of a turn.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum AgentSound {
    #[default]
    Never,
    WhenHidden,
    Always,
}

impl AgentSound {
    pub(crate) fn should_play(self, visible: bool) -> bool {
        match self {
            Self::Never => false,
            Self::WhenHidden => !visible,
            Self::Always => true,
        }
    }
}

/// The maximum reading width of a full-screen conversation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ContentWidth {
    #[default]
    Standard,
    Wide,
    Full,
}

/// Automatic schema context. Explicitly picked objects and filter targets are independent.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum InlineSchema {
    #[default]
    SqlAndPrompt,
    Sql,
    Manual,
}

/// A global restriction can require review or block a class of tools. It never grants access.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ToolPolicy {
    #[default]
    Inherit,
    Confirm,
    Deny,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ToolPermissions {
    pub(crate) default: ToolPolicy,
    pub(crate) skill: ToolPolicy,
    pub(crate) structure: ToolPolicy,
    pub(crate) plan: ToolPolicy,
    pub(crate) query: ToolPolicy,
    pub(crate) write: ToolPolicy,
    pub(crate) plugin: ToolPolicy,
}

/// These options are intentionally separate from credentials, saved consents and tool policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Preferences {
    pub(crate) enabled: bool,
    pub(crate) tool_permissions: ToolPermissions,
    pub(crate) agent_button: bool,
    pub(crate) inline_button: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) default_width: Option<Amount<27, 60>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) default_height: Option<Amount<18, 42>>,
    pub(crate) play_sound_when_agent_done: AgentSound,
    pub(crate) open_thread_list: bool,
    pub(crate) thread_list_on_right: bool,
    pub(crate) thread_list_width: Amount<12, 24>,
    pub(crate) content_width: ContentWidth,
    pub(crate) message_editor_min_lines: Amount<1, 8>,
    pub(crate) show_turn_stats: bool,
    pub(crate) expand_tool_results: bool,
    pub(crate) require_sql_review: bool,
    pub(crate) auto_compact: bool,
    pub(crate) auto_compact_threshold: Amount<50, 100>,
    pub(crate) max_requests: Amount<2, 20>,
    pub(crate) query_timeout_seconds: Amount<1, 30>,
    pub(crate) max_result_rows: Amount<1, 50>,
    pub(crate) insert_at_cursor: bool,
    pub(crate) inline_schema: InlineSchema,
    pub(crate) prompt_history: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            enabled: true,
            tool_permissions: ToolPermissions::default(),
            agent_button: true,
            inline_button: true,
            default_width: None,
            default_height: None,
            play_sound_when_agent_done: AgentSound::default(),
            open_thread_list: false,
            thread_list_on_right: false,
            thread_list_width: Amount(16),
            content_width: ContentWidth::default(),
            message_editor_min_lines: Amount(2),
            show_turn_stats: false,
            expand_tool_results: false,
            require_sql_review: false,
            auto_compact: true,
            auto_compact_threshold: Amount(90),
            max_requests: Amount(20),
            query_timeout_seconds: Amount(30),
            max_result_rows: Amount(50),
            insert_at_cursor: false,
            inline_schema: InlineSchema::SqlAndPrompt,
            prompt_history: true,
        }
    }
}

impl Preferences {
    pub(super) fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Persist one change against the most recently saved profile list and permissions.
pub(crate) fn change_preferences(change: impl Fn(&mut Preferences)) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| {
        change(&mut ai.preferences);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_preserve_existing_ai_settings_and_round_trip_distinct_defaults() -> Result<()> {
        let mut settings: AiSettings = toml::from_str("schemaOnly=true\nuseModifierToSend=true")?;
        assert_eq!(settings.default_mode, DefaultMode::Schema);
        assert!(settings.use_modifier_to_send());
        assert_eq!(settings.preferences, Preferences::default());
        assert!(!toml::to_string(&settings)?.contains("preferences"));
        settings.preferences = Preferences {
            default_width: Some(44.try_into()?),
            default_height: Some(35.try_into()?),
            play_sound_when_agent_done: AgentSound::WhenHidden,
            message_editor_min_lines: 4.try_into()?,
            auto_compact_threshold: 75.try_into()?,
            max_requests: 5.try_into()?,
            query_timeout_seconds: 10.try_into()?,
            max_result_rows: 8.try_into()?,
            inline_schema: InlineSchema::Manual,
            enabled: false,
            tool_permissions: ToolPermissions {
                default: ToolPolicy::Confirm,
                skill: ToolPolicy::Deny,
                write: ToolPolicy::Deny,
                query: ToolPolicy::Confirm,
                ..ToolPermissions::default()
            },
            prompt_history: false,
            ..Preferences::default()
        };
        let saved = toml::to_string(&settings)?;
        assert!(saved.contains("messageEditorMinLines = 4"));
        assert_eq!(toml::from_str::<AiSettings>(&saved)?, settings);
        Ok(())
    }

    #[test]
    fn test_should_only_start_a_conversation_at_a_safe_default_mode() -> Result<()> {
        for (toml, expected) in [
            ("schemaOnly=true", DefaultMode::Schema),
            ("schemaOnly=false", DefaultMode::Connection),
            ("defaultMode='minimal'", DefaultMode::Minimal),
            ("defaultMode='schema'", DefaultMode::Schema),
        ] {
            let ai: AiSettings = toml::from_str(toml)?;
            assert_eq!(ai.default_mode, expected);
            let saved = toml::to_string(&ai)?;
            assert!(!saved.contains("schemaOnly"));
            assert_eq!(toml::from_str::<AiSettings>(&saved)?.default_mode, expected);
        }
        for mode in ["read", "write", "bypass"] {
            assert!(toml::from_str::<AiSettings>(&format!("defaultMode='{mode}'")).is_err());
        }
        Ok(())
    }

    #[test]
    fn test_should_read_legacy_open_as_tab_and_write_the_new_dock_setting() -> Result<()> {
        for (original, expected) in [
            ("openAsTab=true", AgentDock::Tab),
            ("openAsTab=false", AgentDock::Right),
            ("dock='bottom'", AgentDock::Bottom),
            ("dock='left'", AgentDock::Left),
        ] {
            let settings: AiSettings = toml::from_str(original)?;
            assert_eq!(settings.dock, expected);
            let saved = toml::to_string(&settings)?;
            assert!(!saved.contains("openAsTab"));
            assert_eq!(toml::from_str::<AiSettings>(&saved)?.dock, expected);
        }
        assert!(toml::from_str::<AiSettings>("dock='nowhere'").is_err());
        Ok(())
    }

    #[test]
    fn test_should_respect_the_thread_visibility_when_playing_an_alert() {
        for visible in [false, true] {
            assert!(AgentSound::Always.should_play(visible));
            assert!(!AgentSound::default().should_play(visible));
            assert_eq!(AgentSound::WhenHidden.should_play(visible), !visible);
        }
    }

    #[test]
    fn test_should_reject_invalid_agent_limits_at_the_settings_boundary() {
        for value in [
            "defaultWidth=26",
            "defaultWidth=61",
            "defaultHeight=17",
            "defaultHeight=43",
            "playSoundWhenAgentDone='unexpected'",
            "threadListWidth=11",
            "threadListWidth=25",
            "contentWidth='giant'",
            "messageEditorMinLines=0",
            "messageEditorMinLines=9",
            "autoCompactThreshold=49",
            "autoCompactThreshold=101",
            "maxRequests=1",
            "maxRequests=21",
            "queryTimeoutSeconds=0",
            "queryTimeoutSeconds=31",
            "maxResultRows=0",
            "maxResultRows=51",
            "inlineSchema='unknown'",
            "toolPermissions={write='allow'}",
        ] {
            assert!(
                toml::from_str::<AiSettings>(&format!("[preferences]\n{value}")).is_err(),
                "{value}"
            );
        }
    }
}
