use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};
static DRAFT_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static SETTINGS_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static DOCK_LAYOUT_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub light_theme: bool,
    pub follow_system: bool,
    pub formatter_lowercase_keywords: bool,
    pub formatter_indent_width: u8,
    pub editor_font_size: u8,
    pub grid_row_height: u8,
    pub result_panel_height: u16,
    pub editor_font_family: String,
    pub connection_sync_path: Option<String>,
    pub ai_endpoint: String,
    pub ai_model: String,
    pub shortcut_overrides: BTreeMap<String, String>,
    pub vim_mode_enabled: bool,
}
impl Default for AppSettings {
    fn default() -> Self {
        Self {
            light_theme: false,
            follow_system: true,
            formatter_lowercase_keywords: false,
            formatter_indent_width: 2,
            editor_font_size: 12,
            grid_row_height: 36,
            result_panel_height: 300,
            editor_font_family: "monospace".into(),
            connection_sync_path: None,
            ai_endpoint: "https://api.openai.com/v1".into(),
            ai_model: String::new(),
            shortcut_overrides: BTreeMap::new(),
            vim_mode_enabled: false,
        }
    }
}
fn path() -> Result<PathBuf> {
    Ok(directories::ProjectDirs::from("dev", "Tabula", "Tabula")
        .context("no application config directory")?
        .config_dir()
        .join("settings.toml"))
}
fn commit_temp_file(
    temporary: &std::path::Path,
    path: &std::path::Path,
    label: &str,
) -> Result<()> {
    match fs::rename(temporary, path) {
        Ok(()) => Ok(()),
        Err(error) if path.exists() => {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let backup = path.with_extension(format!("backup.{}.{}", std::process::id(), nonce));
            fs::rename(path, &backup)
                .with_context(|| format!("preserve {} after {error}", path.display()))?;
            if let Err(replace_error) = fs::rename(temporary, path) {
                return match fs::rename(&backup, path) {
                    Ok(()) => Err(replace_error)
                        .with_context(|| format!("{label}; previous file was restored")),
                    Err(restore_error) => Err(anyhow::anyhow!(
                        "{label} failed: {replace_error}; restoring previous file failed: {restore_error}; backup remains at {}",
                        backup.display()
                    )),
                };
            }
            let _ = fs::remove_file(backup);
            Ok(())
        }
        Err(error) => Err(error).with_context(|| label.to_owned()),
    }
}
pub fn load() -> AppSettings {
    path()
        .ok()
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default()
}
fn save_unlocked(settings: &AppSettings) -> Result<()> {
    let p = path()?;
    fs::create_dir_all(p.parent().context("settings path has no parent")?)?;
    let temporary = p.with_extension("toml.tmp");
    fs::write(&temporary, toml::to_string_pretty(settings)?)?;
    commit_temp_file(&temporary, &p, "save settings")
}
pub fn save_if_current(
    settings: &AppSettings,
    revision: u64,
    latest_revision: &Arc<AtomicU64>,
) -> Result<()> {
    let _guard = SETTINGS_WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap();
    if latest_revision.load(Ordering::Relaxed) != revision {
        return Ok(());
    }
    save_unlocked(settings)
}

pub fn set_connection_sync_path(sync_path: Option<String>) -> Result<()> {
    let _guard = SETTINGS_WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap();
    let mut settings = load();
    settings.connection_sync_path = sync_path;
    save_unlocked(&settings)
}

pub fn set_ai_config(endpoint: String, model: String) -> Result<()> {
    let _guard = SETTINGS_WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap();
    let mut settings = load();
    settings.ai_endpoint = endpoint;
    settings.ai_model = model;
    save_unlocked(&settings)
}

pub fn set_shortcut_overrides(overrides: BTreeMap<String, String>) -> Result<()> {
    let _guard = SETTINGS_WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap();
    let mut settings = load();
    settings.shortcut_overrides = overrides;
    save_unlocked(&settings)
}

pub fn set_vim_mode_enabled(enabled: bool) -> Result<()> {
    let _guard = SETTINGS_WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap();
    let mut settings = load();
    settings.vim_mode_enabled = enabled;
    save_unlocked(&settings)
}

pub fn valid_shortcut_syntax(value: &str) -> bool {
    let mut parts = value.split('-').collect::<Vec<_>>();
    let Some(key) = parts.pop() else {
        return false;
    };
    if key.is_empty() || key.len() > 12 {
        return false;
    }
    if parts
        .iter()
        .any(|part| !matches!(*part, "cmd" | "ctrl" | "alt" | "shift" | "fn"))
    {
        return false;
    }
    if !parts.is_empty()
        && parts
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != parts.len()
    {
        return false;
    }
    let supported_key = matches!(
        key,
        "space" | "enter" | "escape" | "tab" | "backspace" | "delete"
    ) || (key.len() <= 3
        && key
            .chars()
            .all(|character| character.is_ascii_alphanumeric()))
        || (key.len() == 1 && ".,;/'\\[]=-".contains(key));
    supported_key && shortcut_identity(value).is_some()
}

fn shortcut_identity(value: &str) -> Option<String> {
    let keystroke =
        gpui_kit::Keystroke::parse_with_os(value, gpui_kit::OperatingSystem::Mac).ok()?;
    let modifiers = keystroke.modifiers;
    Some(format!(
        "{}:{}:{}:{}:{}:{}",
        modifiers.control,
        modifiers.alt,
        modifiers.shift,
        modifiers.platform,
        modifiers.function,
        keystroke.key
    ))
}

pub fn valid_shortcut_overrides(overrides: &BTreeMap<String, String>) -> bool {
    const ACTIONS: &[(&str, &[&str])] = &[
        ("command_palette", &["cmd-k", "ctrl-k"]),
        ("new_query", &["cmd-n", "ctrl-n"]),
        ("close_tab", &["cmd-w", "ctrl-w"]),
        ("toggle_sidebar", &["cmd-b", "ctrl-b"]),
        ("toggle_inspector", &["cmd-shift-i", "ctrl-shift-i"]),
        ("execute_query", &["cmd-enter", "ctrl-enter"]),
        ("execute_all", &["cmd-shift-enter", "ctrl-shift-enter"]),
        ("commit_grid", &["cmd-s", "ctrl-s"]),
        ("refresh_objects", &["cmd-r", "ctrl-r", "f5"]),
        ("stop_query", &["cmd-.", "ctrl-.", "escape"]),
    ];
    // Completion is bound outside the configurable action set in `main`, so
    // reserve it here as part of the effective shortcut map.
    let mut effective = std::collections::BTreeSet::from([
        shortcut_identity("ctrl-space").expect("fixed shortcut is valid")
    ]);
    if overrides
        .keys()
        .any(|key| !ACTIONS.iter().any(|(action, _)| action == key))
    {
        return false;
    }
    for (action, defaults) in ACTIONS {
        if let Some(value) = overrides.get(*action) {
            if !valid_shortcut_syntax(value) {
                return false;
            }
            if !effective.insert(shortcut_identity(value).unwrap()) {
                return false;
            }
        } else {
            for default in *defaults {
                let Some(identity) = shortcut_identity(default) else {
                    return false;
                };
                if !effective.insert(identity) {
                    return false;
                }
            }
        }
    }
    true
}
fn dock_layout_path() -> Result<PathBuf> {
    Ok(directories::ProjectDirs::from("dev", "Tabula", "Tabula")
        .context("no application config directory")?
        .config_dir()
        .join("dock-layout.json"))
}
pub fn load_dock_layout() -> Option<String> {
    fs::read_to_string(dock_layout_path().ok()?).ok()
}
pub fn save_dock_layout_if_current(
    layout: &str,
    revision: u64,
    latest_revision: &Arc<AtomicU64>,
) -> Result<()> {
    let _guard = DOCK_LAYOUT_WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap();
    if latest_revision.load(Ordering::Relaxed) != revision {
        return Ok(());
    }
    let path = dock_layout_path()?;
    let parent = path.parent().context("dock layout path has no parent")?;
    fs::create_dir_all(parent)?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, layout)?;
    commit_temp_file(&temporary, &path, "save dock layout")
}
fn draft_path() -> Result<PathBuf> {
    Ok(directories::ProjectDirs::from("dev", "Tabula", "Tabula")
        .context("no application config directory")?
        .data_dir()
        .join("draft.sql"))
}
pub fn load_draft() -> Option<String> {
    fs::read_to_string(draft_path().ok()?).ok()
}
fn drafts_path() -> Result<PathBuf> {
    Ok(directories::ProjectDirs::from("dev", "Tabula", "Tabula")
        .context("no application config directory")?
        .data_dir()
        .join("drafts.json"))
}
pub fn load_drafts() -> Vec<String> {
    if let Ok(path) = drafts_path() {
        if let Ok(contents) = fs::read_to_string(path) {
            if let Ok(drafts) = serde_json::from_str::<Vec<String>>(&contents) {
                return drafts;
            }
        }
    }
    load_draft().into_iter().collect()
}
pub fn save_drafts(drafts: &[String]) -> Result<()> {
    let path = drafts_path()?;
    let parent = path.parent().context("drafts path has no parent")?;
    fs::create_dir_all(parent)?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, serde_json::to_vec(drafts)?)?;
    commit_temp_file(&temporary, &path, "save SQL drafts")
}
pub fn save_drafts_if_current(
    drafts: &[String],
    revision: u64,
    latest_revision: &Arc<AtomicU64>,
) -> Result<()> {
    let _guard = DRAFT_WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap();
    if latest_revision.load(Ordering::Relaxed) != revision {
        return Ok(());
    }
    save_drafts(drafts)
}
