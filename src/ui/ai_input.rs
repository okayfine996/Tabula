//! Context and attachment handling shared by the two AI text fields.
//! The owner supplies the exact connection and retains its own draft and focus.
use gpui_kit::base::{POPUP_PRIORITY, layer_priority};

use super::*;
use crate::{
    config::{ai::AiSettings, dirs::skills_dir},
    i18n::by_locale,
    studio::{
        self as dbtools,
        agent::{
            MAX_SQL,
            skill::{self, Skill},
        },
    },
};

mod evidence;
pub(super) mod files;
pub(super) mod mention;
mod query;

pub(super) use files::Attach;
pub(super) use mention::Mention;

pub(super) trait Composer: Sized + 'static {
    fn field(&self) -> &Entity<TextareaState>;
    fn runtime(&self) -> &Arc<AppRuntime>;
    fn problem(&mut self) -> &mut Option<String>;
    fn target_config(&self) -> &ConnectionConfig;
    fn owner(&self) -> &WeakEntity<Workspace>;
    fn models(&self) -> &AiSettings;
    fn mentions(&self) -> &mention::Mentions;
    fn mentions_mut(&mut self) -> &mut mention::Mentions;
    fn files(&self) -> &files::Files;
    fn files_mut(&mut self) -> &mut files::Files;
    fn accepts_material(&self) -> bool;
    fn reading_material(&self) -> bool {
        self.files().is_reading() || self.mentions().is_reading()
    }
    fn saved_id(&self) -> Option<i64> {
        None
    }
    fn offers_editor_sql(&self) -> bool;
    /// Existing query output is only offered when the request can be previewed.
    fn offers_evidence(&self) -> bool;
    fn source_editor(&self) -> Option<EntityId> {
        None
    }
    /// The inline assistant and the agent guard schema reads independently.
    fn offers_schema(&self) -> bool {
        true
    }
}

impl<T: Composer> Attach for T {}
impl<T: Composer> Mention for T {}

/// Preserve the boundaries of quoted blocks. A leading slash, @-mention or code fence
/// in a model's answer must stay plain, visible text in the new prompt.
pub(super) fn quote<'a>(parts: impl IntoIterator<Item = &'a str>) -> anyhow::Result<String> {
    let mut draft = String::new();
    for part in parts.into_iter().filter(|s| !s.is_empty()) {
        for line in part.lines() {
            anyhow::ensure!(
                draft.len().saturating_add(line.len()).saturating_add(4) <= MAX_SQL,
                by_locale(
                    "内容过长，请复制需要的部分到 Agent 对话。",
                    "The text is too long. Copy the relevant part into an Agent thread.",
                )
            );
            draft.push_str("> ");
            draft.push_str(line);
            draft.push('\n');
        }
        draft.push('\n');
    }
    Ok(draft)
}

/// Load only the exact skill text that is still enabled by the user.
pub(super) async fn skills(chosen: BTreeMap<String, String>) -> anyhow::Result<Vec<Skill>> {
    if chosen.is_empty() {
        return Ok(Vec::new());
    }
    let read = tokio::task::spawn_blocking(move || {
        let folder = skills_dir().context(tr("找不到用户主目录"))?;
        Ok(skill::enabled(&folder, &chosen))
    });
    read.await?
}

/// Place completions at the caret after layout. The list stays inside the window when it flips.
pub(super) fn completion_popup(
    input: &Entity<TextareaState>,
    list: impl IntoElement + 'static,
    fills: bool,
) -> Deferred {
    let input = input.downgrade();
    let menu = canvas(
        move |_, w, cx| {
            let input = input.upgrade()?;
            if !input.focus_handle(cx).is_focused(w) {
                return None;
            }
            let geometry = input.read(cx).prepaint_caret_geometry()?;
            let mut caret = geometry.cursor_bounds();
            caret.origin.y += geometry.scroll_offset().y;
            caret.size.height = geometry.line_height();
            let gap = w.rem_size() * 0.25;
            // Keep the controls below a compact composer clear. GPUI flips
            // the menu to the other side if the preferred side is full.
            let (anchor, edge, dy) = if fills {
                (Anchor::TopLeft, Anchor::BottomLeft, gap)
            } else {
                (Anchor::BottomLeft, Anchor::TopLeft, -gap)
            };
            let mut popup = anchored()
                .anchor(anchor)
                .attach(caret, edge)
                .offset(point(-gap, dy))
                .snap_to_window_with_margin(gap)
                .child(list)
                .into_any_element();
            let space = w.viewport_size().map(AvailableSpace::Definite);
            popup.prepaint_as_root(Point::default(), space, w, cx);
            Some(popup)
        },
        |_, popup, w, cx| {
            if let Some(mut popup) = popup {
                popup.paint(w, cx);
            }
        },
    )
    .absolute();
    deferred(menu).with_priority(layer_priority(POPUP_PRIORITY))
}
