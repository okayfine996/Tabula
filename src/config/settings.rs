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

use super::{dictionary::Template, dirs::project_dirs, palette::CellColors};
use crate::{
    i18n::tr,
    local_file::{MIB, read_text, write_limited},
};

const SETTINGS_LIMIT: u64 = MIB;
const LAYOUT_LIMIT: u64 = 8 * MIB;
const DRAFT_LIMIT: u64 = 64 * MIB;

static DRAFT_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static SETTINGS_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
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
    pub ai_endpoint: String,
    pub ai_model: String,
    pub ai_credential_account: Option<String>,
    pub ai_keyless: bool,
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
            grid_row_height: 36,
            cell_colors: CellColors::default(),
            result_panel_height: 0,
            editor_font_family: "monospace".into(),
            connection_sync_path: None,
            ai_endpoint: "https://api.openai.com/v1".into(),
            ai_model: String::new(),
            ai_credential_account: None,
            ai_keyless: false,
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
    toml::from_str(&text).context(tr("无法解析设置，已保留原文件"))
}

pub fn load() -> AppSettings {
    load_for_edit().unwrap_or_else(|_| {
        tracing::warn!("无法读取本地设置，暂时使用默认值");
        AppSettings::default()
    })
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

pub fn set_ai_config(
    endpoint: String,
    model: String,
    account: String,
    keyless: bool,
) -> Result<()> {
    let _guard = SETTINGS_WRITE_LOCK.get_or_init(|| Mutex::new(())).lock();
    let mut settings = load_for_edit()?;
    settings.ai_endpoint = endpoint;
    settings.ai_model = model;
    settings.ai_credential_account = Some(account);
    settings.ai_keyless = keyless;
    save_unlocked(&settings)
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
