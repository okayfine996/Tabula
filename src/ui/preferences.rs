//! Workspace preferences share navigation, layout and editing conventions with the AI pages.
use gpui_kit::component::{ActiveTheme as _, switch::Switch};

use super::{connections::field, *};
use crate::{
    config::settings::MotionPreference,
    i18n::{Locale, reads_as_failure, tf, tr},
    shortcuts::{self, SHORTCUTS},
};

pub(super) mod about;
pub(super) mod colors;
mod panel;
mod search;
mod transfer;

pub(super) use panel::{Page, Panel, frame_size};

/// Settings rows reserve the leading column for a name and its optional explanation.
pub(super) fn setting_row(
    title: &'static str,
    description: &'static str,
    control: impl IntoElement,
    cx: &App,
) -> Div {
    row()
        .w_full()
        .gap_4()
        .py_3()
        .flex_none()
        .child(column().flex_1().gap_1().text_sm().child(title).when(
            !description.is_empty(),
            |label| {
                label.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(description),
                )
            },
        ))
        .child(div().flex_none().child(control))
}

/// Instant preferences share a compact, labelled switch. Explicit-save forms use checkboxes.
pub(super) fn setting_switch(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
) -> Switch {
    Switch::new(id)
        .small()
        .accessibility_label(label)
        .checked(checked)
}

fn command_bar() -> Div {
    row()
        .flex_none()
        .border_t_1()
        .border_color(line())
        .px_4()
        .h(rems(3.5))
        .gap_2()
}

/// Form buttons stay reachable while validation or a fetched list changes the body height.
pub(super) fn form_footer(remove: Option<Button>, cancel: Button, save: Button) -> Div {
    command_bar()
        .child(
            row()
                .flex_1()
                .min_w_0()
                .children(remove.map(|button| button.max_w_full())),
        )
        .child(cancel)
        .child(save)
}

pub(super) fn section_heading(title: &'static str) -> Div {
    div().text_sm().font_semibold().mb_1().child(title)
}

impl Workspace {
    fn appearance_settings(&self, cx: &Context<Self>) -> Div {
        let current = if self.follow_system_theme {
            0
        } else if self.light_theme {
            1
        } else {
            2
        };
        let locale = self.settings_snapshot.locale;
        let locale_ix = Locale::ALL.iter().position(|&c| c == locale).unwrap_or(0);
        column()
            .child(section_heading(tr("界面")))
            .child(setting_row(
                tr("主题"),
                tr("跟随系统时，Tabula 会随系统切换深浅主题。"),
                TabBar::new("pref-theme-tabs")
                    .segmented()
                    .small()
                    .selected_index(current)
                    .on_click(cx.listener(|s, i: &usize, _, cx| {
                        if *i == 0 {
                            s.use_system_theme(cx);
                        } else {
                            s.light_theme = *i == 1;
                            s.follow_system_theme = false;
                            apply_theme(s.light_theme, cx);
                            s.save_display_settings(false, tr("无法保存主题"), cx);
                            cx.notify();
                        }
                    }))
                    .children(
                        [
                            (I::Monitor, tr("跟随系统")),
                            (I::Sun, tr("浅色")),
                            (I::Moon, tr("深色")),
                        ]
                        .into_iter()
                        .map(|(icon, text)| {
                            Tab::new()
                                .aria_label(text)
                                .child(row().gap(px(6.)).child(glyph(icon, 14.)).child(text))
                        }),
                    ),
                cx,
            ))
            .child(setting_choices(
                "pref-motion",
                tr("动态效果"),
                tr("调整面板和菜单的过渡动画。"),
                match self.settings_snapshot.motion {
                    MotionPreference::System => 0,
                    MotionPreference::Standard => 1,
                    MotionPreference::Reduced => 2,
                },
                &[(0, tr("跟随系统")), (1, tr("标准")), (2, tr("减弱"))],
                |s, v| {
                    s.settings_snapshot.motion = match v {
                        1 => MotionPreference::Standard,
                        2 => MotionPreference::Reduced,
                        _ => MotionPreference::System,
                    };
                },
                cx,
            ))
            .child(setting_row(
                tr("语言 / Language"),
                tr("已打开的输入框提示在重新打开页面后更新"),
                TabBar::new("pref-locale-tabs")
                    .segmented()
                    .small()
                    .selected_index(locale_ix)
                    .on_click(cx.listener(|s, i: &usize, window, cx| {
                        let Some(&choice) = Locale::ALL.get(*i) else {
                            return;
                        };
                        s.settings_snapshot.locale = choice;
                        crate::i18n::set_current(choice);
                        #[cfg(target_os = "macos")]
                        crate::app_menu::refresh(cx);
                        s.save_display_settings(s.follow_system_theme, tr("无法保存语言设置"), cx);
                        s.translate_demo(window, cx);
                        if let Some(panel) = &s.settings_panel {
                            panel.input.update(cx, |input, cx| {
                                input.set_placeholder(tr("搜索设置"), window, cx)
                            });
                        }
                        cx.refresh_windows();
                    }))
                    .children(
                        Locale::ALL
                            .into_iter()
                            .map(|choice| Tab::new().label(choice.label())),
                    ),
                cx,
            ))
    }

    fn font_menu(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let owner = cx.entity();
        let active_font = self.editor_font_family.clone();
        icon_btn("choose-font", I::ChevronDown, tr("选择已安装的等宽字体"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, cx| {
                menu = menu.min_w(px(204.)).max_h(px(285.)).scrollable(true);
                for name in [
                    "monospace",
                    "Menlo",
                    "Monaco",
                    "JetBrains Mono",
                    "Fira Code",
                    "SF Mono",
                    "Cascadia Mono",
                    "Consolas",
                    "DejaVu Sans Mono",
                    "Liberation Mono",
                    "Noto Sans Mono",
                    "Courier New",
                ] {
                    let Some(name) = installed_font(name, cx) else {
                        continue;
                    };
                    if name.eq_ignore_ascii_case(mono_font().as_ref()) {
                        continue;
                    }
                    let title = if name == "monospace" {
                        tf!("默认 · {}", "Default · {}", mono_font())
                    } else {
                        name.clone()
                    };
                    let checked = name == active_font
                        || (name == "monospace"
                            && active_font.eq_ignore_ascii_case(mono_font().as_ref()));
                    menu = menu.item(
                        option_item(&owner, title, move |s, w, cx| {
                            s.fields
                                .font_family
                                .update(cx, |input, cx| input.set_value(name.clone(), w, cx));
                            s.apply_editor_font_family(name.clone(), cx);
                        })
                        .checked(checked),
                    );
                }
                menu
            })
    }

    fn font_size_menu(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let owner = cx.entity();
        let current = self.editor_font_size;
        Button::new("pref-font-size")
            .small()
            .dropdown_caret(true)
            .w(rems(5.))
            .label(current.to_string())
            .accessibility_label(tf!("编辑器字号 {current}", "Editor font size {current}"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                for size in 10..=18 {
                    menu = menu.item(
                        option_item(&owner, size.to_string(), move |s, _, cx| {
                            s.editor_font_size = size;
                            s.save_display_settings(
                                s.follow_system_theme,
                                tr("无法保存外观设置"),
                                cx,
                            );
                            cx.notify();
                        })
                        .checked(size == current),
                    );
                }
                menu
            })
    }

    fn editor_settings(&self, cx: &Context<Self>) -> Div {
        column()
            .child(section_heading(tr("字体")))
            .child(
                row()
                    .items_end()
                    .gap_2()
                    .pt_2()
                    .child(field(tr("SQL 编辑器字体"), &self.fields.font_family))
                    .child(self.font_menu(cx))
                    .child(
                        tool("apply-font", I::Check, tr("应用")).on_click(cx.listener(
                            |s, _, _, cx| {
                                let name = s.fields.font_family.read(cx).value().to_string();
                                s.apply_editor_font_family(name, cx);
                            },
                        )),
                    ),
            )
            .when_some(self.overlay_feedback.clone(), |r, message| {
                r.child(failure_text(message))
            })
            .child(setting_row(
                tr("编辑器字号"),
                "",
                self.font_size_menu(cx),
                cx,
            ))
            .child(rule().mb_4().mt_1())
            .child(section_heading(tr("编辑与格式化")))
            .child(setting_row(
                tr("Vim 模式"),
                tr("在 SQL 编辑器中使用普通模式和插入模式。"),
                setting_switch("pref-vim", tr("Vim 模式"), self.vim_mode_enabled)
                    .on_change(cx.listener(|s, &enabled: &bool, _, cx| s.set_vim(enabled, cx))),
                cx,
            ))
            .child(setting_choices(
                "pref-keyword-case",
                tr("关键字"),
                "",
                u8::from(self.formatter_lowercase_keywords),
                &[(0, tr("大写")), (1, tr("小写"))],
                |s, v| s.formatter_lowercase_keywords = v > 0,
                cx,
            ))
            .child(setting_choices(
                "pref-indent",
                tr("缩进"),
                "",
                self.formatter_indent_width,
                &[
                    (2, tr("2 个空格")),
                    (4, tr("4 个空格")),
                    (8, tr("8 个空格")),
                ],
                |s, v| s.formatter_indent_width = v,
                cx,
            ))
            .child(self.sql_preview(cx))
    }

    fn sql_preview(&self, cx: &App) -> Div {
        let indent = " ".repeat(usize::from(self.formatter_indent_width));
        let sql = format!("SELECT\n{indent}id, name\nFROM customers\nWHERE active = 1");
        let preview = if self.formatter_lowercase_keywords {
            sql.to_ascii_lowercase()
        } else {
            sql
        };
        div()
            .mt_2()
            .p_3()
            .rounded_md()
            .bg(cx.theme().muted)
            .font_family(if self.editor_font_family == "monospace" {
                mono_font()
            } else {
                self.editor_font_family.clone().into()
            })
            .text_size(px(f32::from(self.editor_font_size)))
            .child(preview)
    }

    fn grid_settings(&self, cx: &mut Context<Self>) -> Div {
        column()
            .child(setting_choices(
                "pref-grid-height",
                tr("表格行高"),
                "",
                self.grid_row_height,
                &[(28, tr("紧凑")), (36, tr("标准")), (44, tr("宽松"))],
                |s, v| s.grid_row_height = v,
                cx,
            ))
            .child(rule().mt_1().mb_4())
            .child(self.color_settings(cx))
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

    fn start_recording(&mut self, id: &'static str, w: &mut Window, cx: &mut Context<Self>) {
        self.shortcut_capture = None;
        self.overlay_feedback = None;
        if let Some(panel) = &mut self.settings_panel {
            panel.focus_shortcut(id, w, cx);
        }
        let owner = cx.weak_entity();
        let window = w.window_handle();
        // Intercept before the existing keymap, including Escape and the
        // palette shortcut. Drop the listener when leaving this setting.
        let capture = cx.intercept_keystrokes(move |event, w, cx| {
            if w.window_handle() != window {
                return;
            }
            let _ = owner.update(cx, |s, cx| {
                if s.shortcut_capture.is_none() {
                    return;
                }
                cx.stop_propagation();
                w.prevent_default();
                let key = &event.keystroke;
                if key.is_modifier_key() {
                    return;
                }
                if key.key == "escape" {
                    s.shortcut_capture = None;
                    s.overlay_feedback = None;
                } else {
                    let mut candidate = s.shortcut_draft.clone();
                    candidate.insert(id.to_owned(), key.unparse(OperatingSystem::Mac));
                    match shortcuts::validate(&candidate) {
                        Ok(()) => {
                            s.shortcut_draft = candidate;
                            s.shortcut_capture = None;
                            s.overlay_feedback = None;
                        }
                        Err(reason) => s.overlay_feedback = Some(reason),
                    }
                }
                cx.notify();
            });
        });
        self.shortcut_capture = Some((id, capture));
        cx.notify();
    }

    fn save_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.shortcut_capture = None;
        self.overlay_feedback = Some(match shortcuts::install(&self.shortcut_draft, cx) {
            Err(error) => error.to_string(),
            Ok(()) => {
                match crate::config::settings::set_shortcut_overrides(self.shortcut_draft.clone()) {
                    Ok(()) => {
                        self.settings_snapshot
                            .shortcut_overrides
                            .clone_from(&self.shortcut_draft);
                        tr("快捷键已生效").to_owned()
                    }
                    Err(error) => {
                        let _ = shortcuts::install(&self.settings_snapshot.shortcut_overrides, cx);
                        tf!(
                            "无法保存快捷键 · {error}",
                            "Cannot save the shortcut · {error}"
                        )
                    }
                }
            }
        });
        cx.notify();
    }

    fn shortcut_list(&self, panel: &Panel, cx: &Context<Self>) -> Div {
        let os = cx.platform_info().os;
        column().children(SHORTCUTS.iter().map(|entry| {
            let recording = self
                .shortcut_capture
                .as_ref()
                .is_some_and(|(id, _)| *id == entry.id);
            let customized = self.shortcut_draft.contains_key(entry.id);
            let target = panel.shortcut.as_ref().filter(|(id, _)| *id == entry.id);
            let label = if recording {
                tr("请按组合键").into()
            } else {
                entry.hint(&self.shortcut_draft, os)
            };
            row()
                .h(rems(2.5))
                .gap_2()
                .flex_shrink_0()
                .text_sm()
                .child(div().flex_1().child(tr(entry.label)))
                .child(
                    Button::new(format!("record-shortcut-{}", entry.id))
                        .small()
                        .min_w(rems(5.5))
                        .label(label.clone())
                        .accessibility_label(format!("{} · {label}", tr(entry.label)))
                        .when_some(target, |button, (_, focus)| button.track_focus(focus))
                        .when(recording, |button| button.border_color(cx.theme().primary))
                        .on_click(
                            cx.listener(move |s, _, w, cx| s.start_recording(entry.id, w, cx)),
                        ),
                )
                .child(div().w(rems(1.875)).when(customized, |d| {
                    d.child(
                        icon_btn(
                            format!("reset-shortcut-{}", entry.id),
                            I::RotateCcw,
                            tr("恢复默认快捷键"),
                        )
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.shortcut_capture = None;
                            s.shortcut_draft.remove(entry.id);
                            s.overlay_feedback = shortcuts::validate(&s.shortcut_draft).err();
                            cx.notify();
                        })),
                    )
                }))
        }))
    }

    fn shortcut_footer(&self, cx: &mut Context<Self>) -> Div {
        let recording = self.shortcut_capture.is_some();
        let dirty = self.shortcut_draft != self.settings_snapshot.shortcut_overrides;
        let message = match self.overlay_feedback.clone() {
            Some(done) if done == tr("快捷键已生效") => remark(I::CircleCheck, good(), done),
            Some(reason) => failure_text(div().line_clamp(2).child(reason)),
            None => div()
                .text_xs()
                .text_color(muted())
                .text_center()
                .child(if recording {
                    tr("按 Esc 取消录制")
                } else {
                    tr("点击快捷键后按下新的组合键")
                }),
        };
        command_bar()
            .child(
                tool("reset-bindings", I::RotateCcw, tr("恢复默认"))
                    .disabled(self.shortcut_draft.is_empty())
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.shortcut_capture = None;
                        s.shortcut_draft.clear();
                        s.overlay_feedback = None;
                        cx.notify();
                    })),
            )
            .child(div().flex_1().min_w_0().px_2().child(message))
            .child(
                action_btn("save-bindings", I::Check, tr("应用快捷键"))
                    .disabled(recording || !dirty)
                    .on_click(cx.listener(|s, _, _, cx| s.save_shortcuts(cx))),
            )
    }

    fn plugin_settings(&self, cx: &Context<Self>) -> Div {
        column()
            .gap_3()
            .child(
                row()
                    .justify_between()
                    .child(section_heading(tr("JavaScript 插件")))
                    .child(
                        icon_btn("refresh-plugins", I::RefreshCw, tr("刷新"))
                            .disabled(self.plugin_refreshing)
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.refresh_plugin_catalog(cx);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted())
                    .child(tr("加载前请确认插件要用的权限。每个插件都能读取当前结果，\
                               也能在浏览器中打开网页。插件与 Tabula \
                               共用窗口，只加载可信的插件。")),
            )
            .when(self.plugin_refreshing, |c| {
                c.child(div().text_color(muted()).child(tr("正在读取插件清单…")))
            })
            .when(
                self.plugin_catalog.is_empty() && !self.plugin_refreshing,
                |c| {
                    c.child(
                        div()
                            .text_color(muted())
                            .child(tr(
                                "在应用数据目录的 plugins 文件夹下添加含 gpui-shell.json 的插件。"
                            )),
                    )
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
                    .child(rule())
                    .child(
                        div()
                            .font_medium()
                            .child(format!("{}  {}", plugin.name, plugin.version)),
                    )
                    .map(|item| match &plugin.manifest_error {
                        Some(error) => {
                            item.child(div().text_xs().text_color(danger()).child(error.clone()))
                        }
                        None => item
                            .child(plugin_access(&plugin.access.lines))
                            .children(
                                plugin
                                    .load_error
                                    .clone()
                                    .map(|error| div().text_xs().text_color(danger()).child(error)),
                            )
                            .children(self.agent_tools_hint(&id))
                            .child(tool_row().child(
                                tool(format!("load-{id}"), I::Puzzle, load).on_click(
                                    cx.listener(move |s, _, w, cx| s.load_plugin_panel(&id, w, cx)),
                                ),
                            )),
                    })
            }))
    }

    /// What the last command on this settings page reported.
    fn settings_message(&self) -> Option<String> {
        self.overlay_feedback.clone().or_else(|| {
            let notice = self.notice.lock();
            (*notice != self.preferences_notice).then(|| notice.clone())
        })
    }
}

fn setting_choices(
    id: &'static str,
    title: &'static str,
    description: &'static str,
    selected_value: u8,
    options: &[(u8, &'static str)],
    update: fn(&mut Workspace, u8),
    cx: &Context<Workspace>,
) -> Div {
    let selected_ix = options
        .iter()
        .position(|&(value, _)| value == selected_value)
        .unwrap_or(0);
    let values = options.iter().map(|&(value, _)| value).collect::<Vec<_>>();
    setting_row(
        title,
        description,
        TabBar::new(id)
            .segmented()
            .small()
            .selected_index(selected_ix)
            .on_click(cx.listener(move |s, ix: &usize, _, cx| {
                let Some(&value) = values.get(*ix) else {
                    return;
                };
                update(s, value);
                motion::apply_motion_preference(s.settings_snapshot.motion, cx);
                s.save_display_settings(s.follow_system_theme, tr("无法保存外观设置"), cx);
                cx.notify();
            }))
            .children(options.iter().map(|&(_, label)| {
                Tab::new()
                    .label(label)
                    .aria_label(format!("{title} {label}"))
            })),
        cx,
    )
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
                    crate::config::settings::save_if_current(&settings, revision, &latest_revision)
                })
                .await;
            if let Err(error) = result {
                let _ = this.update(cx, |workspace, cx| {
                    *workspace.notice.lock() = format!("{failure_context} · {error}");
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn apply_editor_font_family(&mut self, family: String, cx: &mut Context<Self>) {
        let family = family.trim();
        let Some(family) = installed_font(family, cx) else {
            self.overlay_feedback = Some(tr("未找到该字体，请从下拉列表中选择已安装的字体").into());
            cx.notify();
            return;
        };
        self.overlay_feedback = None;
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
