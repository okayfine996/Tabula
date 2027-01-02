use std::collections::BTreeSet;

use gpui_kit::component::{
    ActiveTheme as _, Colorize as _, TitleBar, WindowExt as _, kbd::Kbd,
    notification::Notification, switch::Switch,
};

use self::search::{DisplaySetting, SettingsSearch, page_has_children, page_subsections};
use super::*;
use crate::{
    config::settings::{self, AppSettings, DEFAULT_GRID_ROW_HEIGHT, MotionPreference},
    diagnostics::{self, BreadcrumbKind, ViewArea},
    i18n::{Locale, by_locale, reads_as_failure, tf, tr},
    shortcuts::{self, SHORTCUTS},
};

pub(super) mod about;
pub(super) mod colors;
mod display;
mod navigation;
pub(super) use display::menu_button;
mod search;
mod window;

const PAGES: [(&str, &str); 7] = [
    ("display", "常规"),
    ("shortcuts", "快捷键"),
    ("connections", "连接与同步"),
    ("ai", "AI 助手"),
    ("plugins", "插件"),
    ("colors", "数据颜色"),
    ("about", "关于"),
];

/// The height of the action/status bar under a settings page.
const FOOTER_HEIGHT: f32 = 54.;

#[derive(Debug, Default, Clone, Copy, Eq, PartialEq)]
enum FontEditor {
    #[default]
    Menu,
    Editing,
    MissingFont,
}

/// A search can preview other pages without committing navigation. Keep
/// validation and save results with the controls that produced them.
#[derive(Debug, Default)]
struct PageState {
    font: FontEditor,
    shortcuts: Option<Result<(), String>>,
    connection_export_error: Option<String>,
    update_error: Option<String>,
}

/// Keep the keystroke interceptor alive only while recording this command.
#[derive(Debug)]
pub(super) struct ShortcutCapture {
    command: &'static str,
    _recording: shortcuts::Recording,
}

/// Navigation and focus state kept across settings renders.
pub(super) struct SettingsUiState {
    navigation: Vec<navigation::Entry>,
    expanded_pages: BTreeSet<usize>,
    search: SettingsSearch,
    active_section: Option<&'static str>,
    section_before_search: Option<&'static str>,
    content_focus: FocusHandle,
    font_focus: FocusHandle,
    pub(super) root_focus: FocusHandle,
    host: window::Host,
    page: PageState,
}

impl SettingsUiState {
    fn shows(&self, section: &str) -> bool {
        self.active_section.is_none_or(|active| active == section)
            && self.search.sections.contains(&section)
    }

    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            navigation: navigation::entries(cx),
            expanded_pages: BTreeSet::new(),
            search: SettingsSearch::new(""),
            active_section: None,
            section_before_search: None,
            content_focus: cx.focus_handle(),
            font_focus: cx.focus_handle(),
            root_focus: cx.focus_handle(),
            host: window::Host::Closed,
            page: PageState::default(),
        }
    }
}

fn settings_background(cx: &App) -> Hsla {
    let theme = cx.theme();
    if theme.is_dark() {
        theme.background.darken(0.38)
    } else {
        theme.background
    }
}

pub(super) fn page_heading(title: impl Into<SharedString>) -> Div {
    div()
        .text_base()
        .font_medium()
        .line_height(rems(1.5))
        .text_color(ink())
        .max_w_full()
        .truncate()
        .child(title.into())
}

/// Report the failure next to its control, also announcing it to a screen reader.
pub(super) fn settings_error(id: &'static str, message: impl Into<SharedString>) -> AnyElement {
    let message = message.into();
    failure_text(message.clone())
        .id(id)
        .test_support()
        .role(Role::Alert)
        .aria_label(message)
        .into_any_element()
}

/// A quiet divider between groups on one settings page.
pub(super) fn section_header(title: impl Into<SharedString>) -> Div {
    div()
        .pt_1()
        .pb_1p5()
        .line_height(rems(1.125))
        .flex_shrink_0()
        .border_b_1()
        .border_color(hairline())
        .font_family(mono_font())
        .text_xs()
        .text_color(muted())
        .child(title.into())
}

/// Keep labels and reset actions together while controls share a trailing edge.
pub(super) fn setting_item(
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    reset: Option<AnyElement>,
    control: impl IntoElement,
) -> Div {
    let title_row = row()
        .gap_1p5()
        .min_h(rems(1.3125))
        .items_center()
        .child(
            div()
                .min_w_0()
                .text_sm()
                .line_height(rems(1.3125))
                .font_medium()
                .text_color(ink())
                .child(title.into()),
        )
        .children(reset);
    row()
        .py_4()
        .gap_4()
        .min_w_0()
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(hairline())
        .child(
            column()
                .flex_1()
                .max_w(relative(2. / 3.))
                .min_w_0()
                .gap_0p5()
                .child(title_row)
                .child(
                    div()
                        .text_xs()
                        .line_height(rems(1.1875))
                        .text_color(muted())
                        .child(description.into()),
                ),
        )
        .child(div().flex_shrink_0().child(control))
}

pub(super) fn setting_button(id: impl Into<ElementId>, label: &'static str) -> Button {
    Button::new(id).small().h_7().px_2().text_sm().label(label)
}

fn transfer_buttons(
    import_id: &'static str,
    import_label: &'static str,
    export_id: &'static str,
    export_label: &'static str,
    import: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    export: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    row()
        .gap_2()
        .child(
            setting_button(import_id, by_locale("导入…", "Import…"))
                .accessibility_label(import_label)
                .on_click(import),
        )
        .child(
            setting_button(export_id, by_locale("导出…", "Export…"))
                .accessibility_label(export_label)
                .on_click(export),
        )
}

impl Workspace {
    pub(super) fn preferences(&mut self, page: usize, w: &mut Window, cx: &mut Context<Self>) {
        // Opening preferences from the workspace should raise the existing
        // editor without clearing the page, filter or in-progress form.
        if page == 0
            && self
                .settings_ui
                .window()
                .is_some_and(|handle| handle != w.window_handle())
        {
            self.present_settings(w, cx);
            return;
        }
        if page == 3 && (!self.settings_ui.is_open() || self.preferences_page != page) {
            let sections = &self.settings_ui.search.ai;
            let default = self.ai_panel.read(cx).section();
            let target = if self.settings_ui.is_open() && !sections.contains(&default) {
                sections.first().copied().unwrap_or(default)
            } else {
                default
            };
            self.ai_preferences(target, w, cx);
            return;
        }
        self.show_preferences(page, w, cx);
    }

    pub(super) fn show_preferences(&mut self, page: usize, w: &mut Window, cx: &mut Context<Self>) {
        if page != 3
            && self.settings_ui.is_open()
            && (self.preferences_page == 3
                || self.settings_ui.search.active_page(self.preferences_page) == Some(3))
        {
            self.ai_panel.update(cx, |panel, cx| panel.dismiss(w, cx));
        }
        if !self.settings_ui.is_open() {
            if self.agent_return_focus.is_none() {
                self.agent_return_focus = self.focused_agent_input(w, cx);
            }
            self.shortcut_draft
                .clone_from(&self.settings_snapshot.shortcut_overrides);
        }
        // A workspace command naming a page (e.g. About or model settings)
        // should still reach it when an unrelated search is active.
        if self.settings_ui.window() != Some(w.window_handle())
            && !self.settings_ui.search.query.is_empty()
        {
            self.clear_settings_search(w, cx);
        }
        self.preferences_page = page;
        self.settings_ui.active_section = None;
        self.settings_ui.section_before_search = None;
        if page == 3 {
            self.settings_ui.expanded_pages.insert(3);
        }
        self.preferences_notice.clone_from(&self.notice.lock());
        self.shortcut_capture = None;
        if page == 4 {
            self.refresh_plugin_catalog(cx);
        }
        if page == about::PAGE {
            Self::close_crash_notice(w, cx);
        }
        diagnostics::record_breadcrumb(BreadcrumbKind::ViewChanged(if page == about::PAGE {
            ViewArea::About
        } else {
            ViewArea::Settings
        }));
        self.settings_ui.page = PageState::default();
        self.present_settings(w, cx);
        cx.notify();
    }

    /// Programmatic set_value does not emit InputEvent::Change.
    fn clear_settings_search(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.fields
            .settings_search
            .update(cx, |input, cx| input.set_value("", w, cx));
        self.search_settings(cx);
        if self.settings_ui.window() == Some(w.window_handle()) {
            w.focus(&self.fields.settings_search.focus_handle(cx), cx);
        }
    }

    /// A search previews other pages without committing a navigation change.
    /// Clear the query to restore the selected page and its exact subsection.
    fn search_settings(&mut self, cx: &mut Context<Self>) {
        let query = self.fields.settings_search.read(cx).value();
        let previous = self.settings_ui.search.active_page(self.preferences_page);
        let search = SettingsSearch::new(&query);
        if search.query.is_empty() {
            if let Some(section) = self.settings_ui.section_before_search.take() {
                self.settings_ui.active_section = Some(section);
            }
        } else if let Some(section) = self.settings_ui.active_section.take() {
            self.settings_ui.section_before_search = Some(section);
        }
        let active = search.active_page(self.preferences_page);
        if active == Some(3) {
            self.preview_ai_preferences(&search.ai, cx);
        } else if previous == Some(3) {
            self.preview_ai_preferences(&[], cx);
        }
        if active == Some(4) && previous != active {
            self.refresh_plugin_catalog(cx);
        }
        self.settings_ui.search = search;
        cx.notify();
    }

    fn open_settings_file(&self, window: &mut Window, cx: &mut Context<Self>) {
        let runtime = self.runtime.clone();
        let host = window.window_handle();
        cx.spawn(async move |_, cx| {
            let result = runtime.run_blocking(settings::ensure_settings_file).await;
            let _ = host.update(cx, |_, window, cx| match result {
                Ok(path) => cx.open_with_system(&path),
                Err(error) => {
                    let message = tf!(
                        "无法打开 settings.toml · {error}",
                        "Could not open settings.toml · {error}"
                    );
                    window.push_notification(Notification::error(message), cx);
                }
            });
        })
        .detach();
    }

    fn choose_connection_export(&mut self, encrypted: bool, cx: &mut Context<Self>) {
        self.settings_ui.page.connection_export_error = None;
        let receiver = cx.prompt_for_new_path(
            std::path::Path::new("."),
            Some(if encrypted {
                "tabula-sync.json"
            } else {
                "connections.toml"
            }),
        );
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |s, cx| match result {
                Ok(Ok(Some(path))) if encrypted => s.export_encrypted_connections_to(path, cx),
                Ok(Ok(Some(path))) => s.export_connection_configs_to(path, cx),
                Ok(Ok(None)) => {}
                _ => {
                    s.settings_ui.page.connection_export_error =
                        Some(tr("无法打开保存窗口").into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn choose_connection_import(&self, encrypted: bool, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("导入连接配置").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            if let Some(path) = paths.into_iter().next() {
                let _ = this.update(cx, |s, cx| {
                    if encrypted {
                        s.import_encrypted_connections_from(path, cx)
                    } else {
                        s.import_connection_configs_from(path, cx)
                    }
                });
            }
        })
        .detach();
    }

    fn choose_ncx_export(&mut self, cx: &mut Context<Self>) {
        self.settings_ui.page.connection_export_error = None;
        let receiver = cx.prompt_for_new_path(std::path::Path::new("."), Some("connections.ncx"));
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |s, cx| match result {
                Ok(Ok(Some(path))) => s.export_navicat_ncx_to(path, cx),
                Ok(Ok(None)) => {}
                _ => {
                    s.settings_ui.page.connection_export_error =
                        Some(tr("无法打开保存窗口").into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn choose_ncx_import(&self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("导入 Navicat (.ncx)").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            if let Some(path) = paths.into_iter().next() {
                let _ = this.update(cx, |s, cx| s.import_navicat_ncx_from(path, cx));
            }
        })
        .detach();
    }

    pub(super) fn shortcut_hint(&self, id: &str, cx: &App) -> String {
        SHORTCUTS
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| {
                entry.hint(
                    &self.settings_snapshot.shortcut_overrides,
                    cx.platform_info().os,
                )
            })
            .unwrap_or_default()
    }

    fn stop_recording(&mut self) {
        self.shortcut_capture = None;
        self.settings_ui.page.shortcuts = None;
    }

    fn start_recording(&mut self, command: &'static str, w: &mut Window, cx: &mut Context<Self>) {
        self.stop_recording();
        let recording = shortcuts::record(
            &self.settings_ui.content_focus,
            w,
            cx,
            move |s, key, cx| {
                let mut candidate = s.shortcut_draft.clone();
                candidate.insert(command.to_owned(), key);
                match shortcuts::validate_global(&candidate, cx) {
                    Ok(()) => {
                        s.shortcut_draft = candidate;
                        s.stop_recording();
                    }
                    Err(reason) => s.settings_ui.page.shortcuts = Some(Err(reason)),
                }
            },
            Self::stop_recording,
        );
        self.shortcut_capture = Some(ShortcutCapture {
            command,
            _recording: recording,
        });
        cx.notify();
    }

    fn save_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.shortcut_capture = None;
        self.settings_ui.page.shortcuts =
            Some(match shortcuts::install(&self.shortcut_draft, cx) {
                Err(error) => Err(error.to_string()),
                Ok(()) => match settings::set_shortcut_overrides(self.shortcut_draft.clone()) {
                    Ok(()) => {
                        self.settings_snapshot
                            .shortcut_overrides
                            .clone_from(&self.shortcut_draft);
                        Ok(())
                    }
                    Err(error) => {
                        let _ = shortcuts::install(&self.settings_snapshot.shortcut_overrides, cx);
                        Err(tf!(
                            "无法保存快捷键 · {error}",
                            "Cannot save the shortcut · {error}"
                        ))
                    }
                },
            });
        cx.notify();
    }

    fn shortcut_list(&self, cx: &mut Context<Self>) -> Div {
        let os = cx.platform_info().os;
        column()
            .child(section_header(by_locale("按键绑定", "Key Bindings")))
            .children(self.settings_ui.search.shortcuts.iter().filter_map(|&i| {
                let entry = SHORTCUTS.get(i)?;
                let recording = self
                    .shortcut_capture
                    .as_ref()
                    .is_some_and(|capture| capture.command == entry.id);
                let customized = self.shortcut_draft.contains_key(entry.id);
                let name = tr(entry.label);
                let label = if recording {
                    tr("请按组合键").into()
                } else {
                    entry.hint(&self.shortcut_draft, os)
                };
                let action = tf!(
                    "更改“{name}”快捷键 · {label}",
                    "Change shortcut for {name} · {label}"
                );
                Some(
                    row()
                        .h(rems(2.6))
                        .gap_2()
                        .flex_shrink_0()
                        .border_b_1()
                        .border_color(hairline())
                        .text_sm()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(ink())
                                .child(name),
                        )
                        .when(customized, |d| {
                            d.child(
                                icon_btn(
                                    format!("reset-shortcut-{}", entry.id),
                                    I::RotateCcw,
                                    tf!("恢复“{name}”的默认快捷键", "Reset shortcut for {name}"),
                                )
                                .on_click(cx.listener(
                                    move |s, _, w, cx| {
                                        s.shortcut_capture = None;
                                        w.focus(&s.settings_ui.content_focus, cx);
                                        s.shortcut_draft.remove(entry.id);
                                        s.settings_ui.page.shortcuts =
                                            shortcuts::validate(&s.shortcut_draft).err().map(Err);
                                        cx.notify();
                                    },
                                )),
                            )
                        })
                        .child(
                            Button::new(format!("record-shortcut-{}", entry.id))
                                .outline()
                                .small()
                                .accessibility_label(action)
                                .h_7()
                                .min_w(rems(5.5))
                                .text_size(rems(0.8125))
                                .when(customized || recording, |b| b.text_color(accent()))
                                .when(recording, |b| b.border_color(accent()).bg(selected()))
                                .child(Kbd::label(label).appearance(false))
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.start_recording(entry.id, w, cx)
                                })),
                        ),
                )
            }))
    }

    fn shortcut_footer(&self, cx: &mut Context<Self>) -> Div {
        let recording = self.shortcut_capture.is_some();
        let dirty = self.shortcut_draft != self.settings_snapshot.shortcut_overrides;
        let status = &self.settings_ui.page.shortcuts;
        let hint = if matches!(status, Some(Ok(()))) {
            remark(I::CircleCheck, good(), tr("快捷键已生效"))
        } else {
            div()
                .text_xs()
                .text_color(muted())
                .text_center()
                .child(if recording {
                    tr("按 Esc 取消录制")
                } else {
                    tr("点击快捷键后按下新的组合键")
                })
        };
        let actions = row()
            .h(px(FOOTER_HEIGHT))
            .gap_2()
            .child(
                tool("reset-bindings", I::RotateCcw, tr("恢复默认"))
                    .disabled(self.shortcut_draft.is_empty())
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.stop_recording();
                        s.shortcut_draft.clear();
                        cx.notify();
                    })),
            )
            .child(div().flex_1().min_w_0().px_2().child(hint))
            .child(
                action_btn("save-bindings", I::Check, tr("应用快捷键"))
                    .disabled(recording || !dirty)
                    .on_click(cx.listener(|s, _, _, cx| s.save_shortcuts(cx))),
            );
        // Both command names must fit even when the two actions take most
        // of the width. Let the error wrap above them at the minimum size.
        let mut footer = column()
            .border_t_1()
            .border_color(line())
            .px_8()
            .flex_shrink_0();
        if let Some(Err(reason)) = status {
            footer = footer.child(
                div()
                    .pt_2()
                    .child(settings_error("shortcut-error", reason.clone())),
            );
        }
        footer.child(actions)
    }

    fn connections_sync_page(&self, cx: &mut Context<Self>) -> Div {
        let mut page = column().gap_5();
        if self.settings_ui.shows("connections-io") {
            page = page.child(
                column()
                    .child(section_header(by_locale("导入与导出", "Import & Export")))
                    .child(setting_item(
                        by_locale("TOML 连接配置", "TOML Connections"),
                        tr("导出 TOML 仅包含连接信息，密码保留在本机系统凭据库中。"),
                        None,
                        transfer_buttons(
                            "config-import",
                            tr("导入 TOML"),
                            "config-export",
                            tr("导出 TOML"),
                            cx.listener(|s, _, _, cx| s.choose_connection_import(false, cx)),
                            cx.listener(|s, _, _, cx| s.choose_connection_export(false, cx)),
                        ),
                    ))
                    .child(setting_item(
                        "Navicat (.ncx)",
                        by_locale(
                            "在 Tabula 和 Navicat 之间迁移连接配置。",
                            "Move connection profiles between Tabula and Navicat.",
                        ),
                        None,
                        transfer_buttons(
                            "ncx-import",
                            tr("导入 Navicat (.ncx)"),
                            "ncx-export",
                            tr("导出 Navicat (.ncx)"),
                            cx.listener(|s, _, _, cx| s.choose_ncx_import(cx)),
                            cx.listener(|s, _, _, cx| s.choose_ncx_export(cx)),
                        ),
                    )),
            );
        }

        if self.settings_ui.shows("encrypted-sync") {
            let input = |label: &'static str, field: &Entity<InputState>| {
                div()
                    .w(rems(12.))
                    .child(Input::new(field).small().aria_label(label))
            };
            page = page.child(
                column()
                    .child(section_header(tr("加密同步")))
                    .child(setting_item(
                        tr("同步口令"),
                        by_locale(
                            "使用至少 12 个字符的口令加密连接配置。",
                            "Use at least 12 characters to encrypt your connections.",
                        ),
                        None,
                        input(tr("同步口令"), &self.fields.connection_sync_passphrase),
                    ))
                    .child(setting_item(
                        tr("本地同步目录"),
                        by_locale(
                            "填写由 iCloud、WebDAV 或 Git 同步的本地目录路径。",
                            "Enter a local folder path synced by iCloud, WebDAV or Git.",
                        ),
                        None,
                        input(tr("本地同步目录"), &self.fields.connection_sync_folder),
                    ))
                    .child(setting_item(
                        by_locale("自动同步", "Automatic Sync"),
                        by_locale(
                            "在此目录中同步连接。停止同步后会保留本地加密文件。",
                            "Sync connections in this folder. Stopping sync keeps the encrypted \
                             file.",
                        ),
                        None,
                        row()
                            .gap_2()
                            .child(
                                setting_button("enable-sync", tr("启用"))
                                    .accessibility_label(tr("开启同步"))
                                    .on_click(cx.listener(|s, _, _, cx| s.enable_auto_sync(cx))),
                            )
                            .child(
                                setting_button("disable-sync", tr("停用"))
                                    .accessibility_label(tr("停止同步"))
                                    .on_click(cx.listener(|s, _, _, cx| s.disable_auto_sync(cx))),
                            ),
                    ))
                    .child(setting_item(
                        by_locale("加密包", "Encrypted Package"),
                        by_locale(
                            "用同步口令导入或导出一份加密的连接配置。",
                            "Use the sync passphrase to import or export an encrypted copy of \
                             your connections.",
                        ),
                        None,
                        transfer_buttons(
                            "bundle-import",
                            tr("导入加密包"),
                            "bundle-export",
                            tr("导出加密包"),
                            cx.listener(|s, _, _, cx| s.choose_connection_import(true, cx)),
                            cx.listener(|s, _, _, cx| s.choose_connection_export(true, cx)),
                        ),
                    )),
            );
        }
        page
    }

    fn plugins_page(&self, cx: &mut Context<Self>) -> Div {
        column()
            .child(section_header(tr("JavaScript 插件")))
            .child(setting_item(
                by_locale("插件权限", "Plugin Permissions"),
                tr("加载前请确认插件要用的权限。每个插件都能读取当前结果，\
                    也能在浏览器中打开网页。插件与 Tabula 共用窗口，只加载可信的插件。"),
                None,
                setting_button("refresh-plugins", tr("刷新"))
                    .disabled(self.plugin_refreshing)
                    .loading(self.plugin_refreshing)
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.refresh_plugin_catalog(cx);
                        cx.notify();
                    })),
            ))
            .when(self.plugin_refreshing, |c| {
                c.child(
                    div()
                        .pt_4()
                        .text_color(muted())
                        .child(tr("正在读取插件清单…")),
                )
            })
            .when(
                self.plugin_catalog.is_empty() && !self.plugin_refreshing,
                |c| {
                    c.child(div().pt_4().text_xs().text_color(muted()).child(tr(
                        "在应用数据目录的 plugins 文件夹下添加含 gpui-shell.json 的插件。",
                    )))
                },
            )
            .when_some(self.plugin_manager_error.clone(), |c, e| {
                c.child(div().text_color(danger()).child(e))
            })
            .children(self.plugin_catalog.iter().map(|plugin| {
                let id = plugin.id.clone();
                let load = if self.is_plugin_running(&id) {
                    tr("重新加载插件")
                } else {
                    tr("加载插件")
                };
                column()
                    .gap_2()
                    .py_4()
                    .border_b_1()
                    .border_color(hairline())
                    .child(
                        div()
                            .font_medium()
                            .child(format!("{}  {}", plugin.name, plugin.version)),
                    )
                    .map(|item| match &plugin.manifest_error {
                        Some(error) => {
                            item.child(div().text_xs().text_color(danger()).child(error.clone()))
                        }
                        None => {
                            item.child(plugin_access(&plugin.access.lines))
                                .children(
                                    plugin.load_error.clone().map(|error| {
                                        div().text_xs().text_color(danger()).child(error)
                                    }),
                                )
                                .children(self.agent_tools_hint(&id))
                                .child(row().justify_end().child(
                                    setting_button(format!("load-{id}"), load).on_click(
                                        cx.listener(move |s, _, _, cx| {
                                            let id = id.clone();
                                            s.with_workspace_window(cx, move |s, w, cx| {
                                                s.load_plugin_panel(&id, w, cx);
                                            });
                                        }),
                                    ),
                                ))
                        }
                    })
            }))
    }

    fn settings_empty_search(&self, query: &str, cx: &mut Context<Self>) -> Div {
        column()
            .py_12()
            .items_center()
            .justify_center()
            .gap_3()
            .child(glyph(I::Search, 28.).text_color(muted()))
            .child(
                div()
                    .text_sm()
                    .font_semibold()
                    .text_color(ink())
                    .child(by_locale("未找到匹配的设置", "No Results")),
            )
            .child(
                div()
                    .max_w_full()
                    .truncate()
                    .text_xs()
                    .text_color(muted())
                    .child(tf!(
                        "没有与“{query}”相关的设置项。",
                        "No settings match “{query}”."
                    )),
            )
            .child(
                Button::new("settings-empty-clear")
                    .outline()
                    .small()
                    .label(by_locale("清除搜索", "Clear Search"))
                    .on_click(cx.listener(|s, _, w, cx| s.clear_settings_search(w, cx))),
            )
    }

    fn settings_content(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let search = &self.settings_ui.search;
        let active_page = search.active_page(self.preferences_page);
        let no_results = active_page.is_none();
        let active_page = active_page.unwrap_or(self.preferences_page);

        let message = (!no_results && matches!(active_page, 2 | 4))
            .then(|| self.settings_message(active_page))
            .flatten();

        let content = if no_results {
            self.settings_empty_search(&search.query, cx)
        } else {
            match active_page {
                1 => self.shortcut_list(cx),
                2 => self.connections_sync_page(cx),
                3 => column().child(self.ai_panel.clone()),
                4 => self.plugins_page(cx),
                5 => self.color_settings(cx),
                about::PAGE => self.about_page(cx),
                _ => self.display_settings(cx),
            }
        };

        let top_bar = row()
            .h(rems(4.375))
            .px_8()
            .flex_shrink_0()
            .justify_between()
            .items_center()
            .child(
                div()
                    .px_1()
                    .line_height(rems(1.375))
                    .rounded_sm()
                    .bg(Hsla::from(info()).opacity(0.18))
                    .text_sm()
                    .font_medium()
                    .text_color(info())
                    .child(by_locale("用户", "User")),
            )
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(
                Button::new("edit-settings-file")
                    .outline()
                    .small()
                    .h(rems(1.375))
                    .px_1p5()
                    .text_sm()
                    .label(by_locale(
                        "在 settings.toml 中编辑",
                        "Edit in settings.toml",
                    ))
                    .on_click(cx.listener(|s, _, w, cx| s.open_settings_file(w, cx))),
            );

        // A shared scroll handle would carry the offset from a long list
        // into unrelated pages, hiding their first controls.
        let destination = if no_results {
            "empty"
        } else if active_page == 3 {
            self.ai_panel.read(cx).section().destination().0
        } else {
            self.settings_ui
                .active_section
                .unwrap_or(PAGES[active_page].0)
        };
        let right_body = column()
            .flex_1()
            .min_h_0()
            .track_focus(&self.settings_ui.content_focus)
            .child(
                column()
                    .px_8()
                    .pb_8()
                    .when(!no_results && active_page != 3, |col| {
                        col.child(page_heading(tr(PAGES[active_page].1)).mb_3())
                    })
                    .child(content)
                    .overflow_y_scrollbar()
                    .id((destination, usize::from(!search.query.is_empty()))),
            );

        let right_pane = column()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(settings_background(cx))
            .child(top_bar)
            .child(right_body)
            .when(!no_results && active_page == 1, |pane| {
                pane.child(self.shortcut_footer(cx))
            })
            .when_some(message, |pane, message| {
                let failed = reads_as_failure(&message);
                pane.child(
                    row()
                        .id("settings-status")
                        .test_support()
                        .role(if failed { Role::Alert } else { Role::Status })
                        .aria_label(message.clone())
                        .h(px(FOOTER_HEIGHT))
                        .bg(panel())
                        .border_t_1()
                        .border_color(line())
                        .px_8()
                        .child(div().flex_1().min_w_0().text_xs().text_color(muted()).map(
                            |note| {
                                let text = div().line_clamp(2).child(message);
                                note.child(if failed { failure_text(text) } else { text })
                            },
                        )),
                )
            });

        row()
            .w_full()
            .flex_1()
            .min_h_0()
            .items_start()
            // Blur is reported after a frame. Release the interceptor before
            // the search box can receive the next character in that frame.
            .when(self.shortcut_capture.is_some(), |settings| {
                settings.capture_any_mouse_down(cx.listener(|s, _, _, cx| {
                    s.stop_recording();
                    cx.notify();
                }))
            })
            .child(self.settings_sidebar(active_page, window, cx))
            .child(right_pane)
    }

    /// What the last command on this settings page reported.
    fn settings_message(&self, page: usize) -> Option<String> {
        if page == 2
            && let Some(error) = &self.settings_ui.page.connection_export_error
        {
            return Some(error.clone());
        }
        let notice = self.notice.lock();
        (*notice != self.preferences_notice).then(|| notice.clone())
    }
}

impl Workspace {
    pub(super) fn save_display_settings(
        &self,
        follow_system: bool,
        failure_context: &'static str,
        cx: &mut Context<Self>,
    ) {
        let mut settings = self.settings_snapshot.clone();
        settings.light_theme = self.light_theme;
        settings.follow_system = follow_system;
        settings.formatter_lowercase_keywords = self.formatter_lowercase_keywords;
        settings.formatter_indent_width = self.formatter_indent_width;
        settings.editor_font_size = self.editor_font_size;
        settings.grid_row_height = self.grid_row_height;
        settings.result_panel_height = self.result_panel_height as u16;
        settings.editor_font_family = self.editor_font_family.clone();
        let runtime = self.runtime.clone();
        let revision = self.settings_revision.fetch_add(1, Ordering::Relaxed) + 1;
        let latest_revision = self.settings_revision.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(150))
                .await;
            if latest_revision.load(Ordering::Relaxed) != revision {
                return;
            }
            let result = runtime
                .run_blocking(move || {
                    settings::save_if_current(&settings, revision, &latest_revision)
                })
                .await;
            if let Err(error) = result {
                let _ = this.update(cx, |workspace, cx| {
                    let message = format!("{failure_context} · {error}");
                    if let Some(settings) = workspace.settings_ui.window() {
                        let _ = settings.update(cx, |_, w, cx| {
                            w.push_notification(Notification::error(message.clone()), cx);
                        });
                    }
                    *workspace.notice.lock() = message;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn apply_editor_font_family(&mut self, family: String, cx: &mut Context<Self>) {
        let family = family.trim();
        let Some(family) = installed_font(family, cx) else {
            self.settings_ui.page.font = FontEditor::MissingFont;
            cx.notify();
            return;
        };
        self.settings_ui.page.font = FontEditor::Menu;
        self.editor_font_family = family;
        self.save_display_settings(self.follow_system_theme, tr("无法保存编辑器字体设置"), cx);
        cx.notify();
    }

    pub(super) fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.light_theme = !self.light_theme;
        apply_theme(self.light_theme, cx);
        self.follow_system_theme = false;
        self.save_display_settings(false, tr("主题已切换，保存设置失败"), cx);
        cx.notify();
    }

    pub(super) fn use_system_theme(&mut self, cx: &mut Context<Self>) {
        self.follow_system_theme = true;
        self.save_display_settings(true, tr("已跟随系统主题，保存设置失败"), cx);
        cx.notify();
    }
}

fn plugin_access(lines: &[String]) -> Div {
    let list = column().gap_1().text_xs().text_color(muted());
    if lines.is_empty() {
        return list.child(tr("没有申请额外权限"));
    }
    list.child(tr("加载后可以：")).children(
        lines
            .iter()
            .map(|line| div().text_color(warning()).child(format!("• {line}"))),
    )
}
