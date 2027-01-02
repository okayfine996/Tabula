use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::{
    ai::{AiSettings, Change, LegacyAi},
    dictionary::Template,
    dirs::project_dirs,
    palette::CellColors,
};
use crate::{
    i18n::tr,
    local_file::{MIB, read_text, write_limited},
};

const SETTINGS_LIMIT: u64 = MIB;
const LAYOUT_LIMIT: u64 = 8 * MIB;
const DRAFT_LIMIT: u64 = 64 * MIB;
/// The compact preset leaves room for a full result row even in a short split.
pub(crate) const DEFAULT_GRID_ROW_HEIGHT: u8 = 28;

static DRAFT_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static SETTINGS_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
/// Only used to order asynchronous callbacks within this running application.
static AI_WRITE_ORDER: AtomicU64 = AtomicU64::new(0);
static DOCK_LAYOUT_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
/// Controls how Tabula responds to the operating system's reduced-motion setting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MotionPreference {
    /// Follow the operating system's reduced-motion accessibility setting.
    #[default]
    System,
    /// Keep transitions and springs active regardless of the OS setting.
    Standard,
    /// Reduce motion to instant state changes regardless of the OS setting.
    Reduced,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub light_theme: bool,
    pub follow_system: bool,
    pub motion: MotionPreference,
    pub formatter_lowercase_keywords: bool,
    pub formatter_indent_width: u8,
    pub editor_font_size: u8,
    pub grid_row_height: u8,
    #[serde(rename = "cellColors")]
    pub(crate) cell_colors: CellColors,
    /// Zero lets the workbench adapt the split to the current window.
    pub result_panel_height: u16,
    pub editor_font_family: String,
    pub connection_sync_path: Option<String>,
    pub ai: AiSettings,
    pub shortcut_overrides: BTreeMap<String, String>,
    pub vim_mode_enabled: bool,
    pub locale: crate::i18n::Locale,
    /// Asks GitHub for a newer version at launch. Off until the user turns it on.
    #[serde(rename = "checkUpdates")]
    pub check_updates: bool,
    #[serde(rename = "dictionaryTemplate")]
    pub(crate) dictionary_template: Template,
}
impl Default for AppSettings {
    fn default() -> Self {
        Self {
            light_theme: false,
            follow_system: true,
            motion: MotionPreference::System,
            formatter_lowercase_keywords: false,
            formatter_indent_width: 2,
            editor_font_size: 14,
            grid_row_height: DEFAULT_GRID_ROW_HEIGHT,
            cell_colors: CellColors::default(),
            result_panel_height: 0,
            editor_font_family: "monospace".into(),
            connection_sync_path: None,
            ai: AiSettings::default(),
            shortcut_overrides: BTreeMap::new(),
            vim_mode_enabled: false,
            locale: crate::i18n::Locale::ZhCn,
            check_updates: false,
            dictionary_template: Template::default(),
        }
    }
}
fn path() -> Result<PathBuf> {
    Ok(project_dirs()
        .context("no application config directory")?
        .config_dir()
        .join("settings.toml"))
}
fn load_for_edit() -> Result<AppSettings> {
    let path = path()?;
    if !path.try_exists()? {
        return Ok(AppSettings {
            locale: crate::i18n::Locale::of_system(),
            ..AppSettings::default()
        });
    }
    let text = read_text(&path, SETTINGS_LIMIT)?;
    parse(&text).context(tr("无法解析设置，已保留原文件"))
}

fn parse(text: &str) -> Result<AppSettings> {
    let mut settings: AppSettings = toml::from_str(text)?;
    if !toml::from_str::<toml::Table>(text)?.contains_key("ai") {
        settings.ai = toml::from_str::<LegacyAi>(text)?.into();
    }
    Ok(settings)
}

pub fn load() -> AppSettings {
    load_for_edit().unwrap_or_else(|_| {
        tracing::warn!("无法读取本地设置，暂时使用默认值");
        AppSettings::default()
    })
}

/// Returns the `settings.toml` path, creating it with current settings if it does not exist yet.
pub fn ensure_settings_file() -> Result<PathBuf> {
    let _guard = SETTINGS_WRITE_LOCK.get_or_init(|| Mutex::new(())).lock();
    let file = path()?;
    if !file.try_exists()? {
        let current = load_for_edit()?;
        save_unlocked(&current)?;
    }
    Ok(file)
}
fn save_unlocked(settings: &AppSettings) -> Result<()> {
    write_limited(
        &path()?,
        toml::to_string_pretty(settings)?.as_bytes(),
        SETTINGS_LIMIT,
    )
}
pub fn save_if_current(
    settings: &AppSettings,
    revision: u64,
    latest_revision: &Arc<AtomicU64>,
) -> Result<()> {
    let _guard = SETTINGS_WRITE_LOCK.get_or_init(|| Mutex::new(())).lock();
    if latest_revision.load(Ordering::Relaxed) != revision {
        return Ok(());
    }
    // Layout saves are debounced. Read the latest unrelated settings under
    // the write lock so a drag cannot undo a keymap or sync change.
    let mut current = load_for_edit()?;
    current.light_theme = settings.light_theme;
    current.follow_system = settings.follow_system;
    current.motion = settings.motion;
    current.formatter_lowercase_keywords = settings.formatter_lowercase_keywords;
    current.formatter_indent_width = settings.formatter_indent_width;
    current.editor_font_size = settings.editor_font_size;
    current
        .editor_font_family
        .clone_from(&settings.editor_font_family);
    current.grid_row_height = settings.grid_row_height;
    current.cell_colors = settings.cell_colors;
    current.result_panel_height = settings.result_panel_height;
    current.locale = settings.locale;
    save_unlocked(&current)
}

pub fn set_connection_sync_path(sync_path: Option<String>) -> Result<()> {
    let _guard = SETTINGS_WRITE_LOCK.get_or_init(|| Mutex::new(())).lock();
    let mut settings = load_for_edit()?;
    settings.connection_sync_path = sync_path;
    save_unlocked(&settings)
}

/// Changes the saved AI models and returns the new list. Nothing is written if `change` fails.
pub(super) fn update_ai(change: &mut Change<'_>) -> Result<AiSettings> {
    let _guard = SETTINGS_WRITE_LOCK.get_or_init(|| Mutex::new(())).lock();
    let mut settings = load_for_edit()?;
    change(&mut settings.ai)?;
    save_unlocked(&settings)?;
    settings.ai.write_order = AI_WRITE_ORDER
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_add(1);
    Ok(settings.ai)
}

/// Re-read the committed AI state after a partially successful credential operation.
/// On a load failure leave the current UI policy intact, including the master switch.
pub(crate) fn reload_ai() -> Result<AiSettings> {
    let _guard = SETTINGS_WRITE_LOCK.get_or_init(|| Mutex::new(())).lock();
    let mut ai = load_for_edit()?.ai;
    ai.write_order = AI_WRITE_ORDER.load(Ordering::Relaxed);
    Ok(ai)
}

pub fn set_shortcut_overrides(overrides: BTreeMap<String, String>) -> Result<()> {
    let _guard = SETTINGS_WRITE_LOCK.get_or_init(|| Mutex::new(())).lock();
    let mut settings = load_for_edit()?;
    settings.shortcut_overrides = overrides;
    save_unlocked(&settings)
}

pub(crate) fn set_dictionary_template(template: Template) -> Result<()> {
    template.validate()?;
    let _guard = SETTINGS_WRITE_LOCK.get_or_init(|| Mutex::new(())).lock();
    let mut settings = load_for_edit()?;
    settings.dictionary_template = template;
    save_unlocked(&settings)
}

pub fn set_check_updates(enabled: bool) -> Result<()> {
    let _guard = SETTINGS_WRITE_LOCK.get_or_init(|| Mutex::new(())).lock();
    let mut settings = load_for_edit()?;
    settings.check_updates = enabled;
    save_unlocked(&settings)
}

pub fn set_vim_mode_enabled(enabled: bool) -> Result<()> {
    let _guard = SETTINGS_WRITE_LOCK.get_or_init(|| Mutex::new(())).lock();
    let mut settings = load_for_edit()?;
    settings.vim_mode_enabled = enabled;
    save_unlocked(&settings)
}

fn dock_layout_path() -> Result<PathBuf> {
    Ok(project_dirs()
        .context("no application config directory")?
        .config_dir()
        .join("dock-layout.json"))
}
pub fn load_dock_layout() -> Option<String> {
    read_text(&dock_layout_path().ok()?, LAYOUT_LIMIT).ok()
}
pub fn save_dock_layout_if_current(
    layout: &str,
    revision: u64,
    latest_revision: &Arc<AtomicU64>,
) -> Result<()> {
    let _guard = DOCK_LAYOUT_WRITE_LOCK.get_or_init(|| Mutex::new(())).lock();
    if latest_revision.load(Ordering::Relaxed) != revision {
        return Ok(());
    }
    write_limited(&dock_layout_path()?, layout.as_bytes(), LAYOUT_LIMIT)
}
fn draft_path() -> Result<PathBuf> {
    Ok(project_dirs()
        .context("no application config directory")?
        .data_dir()
        .join("draft.sql"))
}
pub fn load_draft() -> Option<String> {
    read_text(&draft_path().ok()?, DRAFT_LIMIT).ok()
}
fn drafts_path() -> Result<PathBuf> {
    Ok(project_dirs()
        .context("no application config directory")?
        .data_dir()
        .join("drafts.json"))
}
pub fn load_drafts() -> Vec<String> {
    if let Ok(path) = drafts_path()
        && let Ok(contents) = read_text(&path, DRAFT_LIMIT)
        && let Ok(drafts) = serde_json::from_str::<Vec<String>>(&contents)
    {
        return drafts;
    }
    load_draft().into_iter().collect()
}
pub fn save_drafts(drafts: &[String]) -> Result<()> {
    write_limited(&drafts_path()?, &serde_json::to_vec(drafts)?, DRAFT_LIMIT)
}
pub fn save_drafts_if_current(
    drafts: &[String],
    revision: u64,
    latest_revision: &Arc<AtomicU64>,
) -> Result<()> {
    let _guard = DRAFT_WRITE_LOCK.get_or_init(|| Mutex::new(())).lock();
    if latest_revision.load(Ordering::Relaxed) != revision {
        return Ok(());
    }
    save_drafts(drafts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::Endpoint;

    #[test]
    fn test_should_use_compact_rows_only_when_no_height_was_saved() -> Result<()> {
        assert_eq!(parse("")?.grid_row_height, 28);
        for height in [28, 36, 44] {
            let settings = parse(&format!("grid_row_height = {height}"))?;
            assert_eq!(settings.grid_row_height, height);
        }
        Ok(())
    }

    /// Reads old settings and writes them in the new form.
    fn migrated(text: &str) -> Result<AiSettings> {
        let first = parse(text)?;
        assert_eq!(first.ai, parse(text)?.ai);
        let written = toml::to_string_pretty(&first)?;
        assert!(!written.contains("ai_"), "{written}");
        assert_eq!(parse(&written)?.ai, first.ai);
        Ok(first.ai)
    }

    #[test]
    fn test_should_migrate_the_model_of_older_versions() -> Result<()> {
        let account = "api-key-cd9b6d42a300453185c7b8d392c12d57c5cfd90c753251cc40a56ce52fbeb34e";
        let ai = migrated(&format!(
            "vim_mode_enabled = true\nai_endpoint = \"https://example.org/api/\"\nai_model = \
             \"one\"\nai_credential_account = \"{account}\"\nai_keyless = false\n"
        ))?;
        let profile = ai.default_profile().context("no profile")?;
        assert_eq!(profile.name, "example.org");
        let target = profile.target()?;
        assert_eq!(target.model.as_str(), "one");
        assert_eq!(
            target.endpoint,
            Endpoint::try_from("https://example.org/api")?
        );
        // The key was saved under this name, so it is found again.
        assert_eq!(target.account.as_deref(), Some(account));

        let ai = migrated(
            "ai_endpoint = \"http://localhost:11434/v1\"\nai_model = \"two\"\nai_keyless = true",
        )?;
        let target = ai.default_profile().context("no profile")?.target()?;
        assert_eq!((target.model.as_str(), target.account), ("two", None));
        Ok(())
    }

    #[test]
    fn test_should_not_lose_incomplete_or_invalid_ai_settings() -> Result<()> {
        for text in [
            "",
            "ai_endpoint = \"https://api.openai.com/v1\"\nai_model = \"\"\nai_keyless = false",
        ] {
            assert!(migrated(text)?.profiles().is_empty(), "{text}");
        }
        for text in [
            "ai_endpoint = \"https://example.org\"\nai_model = \"\"",
            "ai_endpoint = \"not an address\"\nai_model = \"one\"",
        ] {
            let ai = migrated(text)?;
            assert_eq!(ai.profiles().len(), 1, "{text}");
            assert!(ai.profiles()[0].target().is_err(), "{text}");
        }
        // Once there is a list, the old values do not come back.
        let ai = parse("ai_model = \"one\"\n[ai]\nprofiles = []")?.ai;
        assert!(ai.profiles().is_empty());
        Ok(())
    }
}
