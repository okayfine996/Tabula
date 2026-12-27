use super::{connections::field, *};
use crate::{
    i18n::{reads_as_failure, tf, tr},
    shortcuts::{self, SHORTCUTS},
};

pub(super) mod about;
pub(super) mod colors;

const PAGES: [(I, &str); 7] = [
    (I::SlidersHorizontal, "外观与编辑器"),
    (I::Keyboard, "快捷键"),
    (I::ArrowLeftRight, "连接与同步"),
    (I::Sparkles, "AI 助手"),
    (I::Puzzle, "插件"),
    (I::Palette, "数据颜色"),
    (I::Info, "关于"),
];

/// The height of the bar under a settings page.
const FOOTER_HEIGHT: f32 = 54.;

impl Workspace {
    pub(super) fn preferences(&mut self, page: usize, w: &mut Window, cx: &mut Context<Self>) {
        if !self.workspace_tools_open {
            self.shortcut_draft
                .clone_from(&self.settings_snapshot.shortcut_overrides);
        }
        self.workspace_tools_open = true;
        self.preferences_page = page;
        self.preferences_notice.clone_from(&self.notice.lock());
        self.shortcut_capture = None;
        if page == 4 {
            self.refresh_plugin_catalog(cx);
        }
        if page == about::PAGE {
            Self::close_crash_notice(w, cx);
        }
        self.overlay_feedback = None;
        if let Some(handle) = &self.workspace_focus {
            w.focus(handle, cx);
        }
        cx.notify();
    }
    fn choose_connection_export(&self, encrypted: bool, cx: &mut Context<Self>) {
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
                    s.overlay_feedback = Some(tr("无法打开保存窗口").into());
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

    fn choose_ncx_export(&self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_new_path(std::path::Path::new("."), Some("connections.ncx"));
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |s, cx| match result {
                Ok(Ok(Some(path))) => s.export_navicat_ncx_to(path, cx),
                Ok(Ok(None)) => {}
                _ => {
                    s.overlay_feedback = Some(tr("无法打开保存窗口").into());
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

    fn display_settings(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let current = if self.follow_system_theme {
            0
        } else if self.light_theme {
            1
        } else {
            2
        };
        let owner = cx.entity();
        let active_font = self.editor_font_family.clone();
        let font_menu = icon_btn("choose-font", I::ChevronDown, tr("选择已安装的等宽字体"))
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
            });
        let locale = self.settings_snapshot.locale;
        let locale_ix = crate::i18n::Locale::ALL
            .iter()
            .position(|&c| c == locale)
            .unwrap_or(0);
        column()
            .gap_3()
            .child(setting_row(
                tr("主题"),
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
            ))
            .child(setting_choices(
                tr("动态效果"),
                match self.settings_snapshot.motion {
                    crate::config::settings::MotionPreference::System => 0,
                    crate::config::settings::MotionPreference::Standard => 1,
                    crate::config::settings::MotionPreference::Reduced => 2,
                },
                &[(0, tr("跟随系统")), (1, tr("标准")), (2, tr("减弱"))],
                |s, v| {
                    s.settings_snapshot.motion = match v {
                        1 => crate::config::settings::MotionPreference::Standard,
                        2 => crate::config::settings::MotionPreference::Reduced,
                        _ => crate::config::settings::MotionPreference::System,
                    };
                },
                window,
                cx,
            ))
            .child(setting_row(
                tr("语言 / Language"),
                TabBar::new("pref-locale-tabs")
                    .segmented()
                    .small()
                    .selected_index(locale_ix)
                    .on_click(cx.listener(|s, i: &usize, window, cx| {
                        let Some(&choice) = crate::i18n::Locale::ALL.get(*i) else {
                            return;
                        };
                        s.settings_snapshot.locale = choice;
                        crate::i18n::set_current(choice);
                        #[cfg(target_os = "macos")]
                        crate::app_menu::refresh(cx);
                        s.save_display_settings(s.follow_system_theme, tr("无法保存语言设置"), cx);
                        s.translate_demo(window, cx);
                        cx.refresh_windows();
                    }))
                    .children(
                        crate::i18n::Locale::ALL
                            .into_iter()
                            .map(|choice| Tab::new().label(choice.label())),
                    ),
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(muted())
                    .child(tr("已打开的输入框提示在重新打开页面后更新")),
            )
            .child(rule().my_1())
            .child(
                row()
                    .items_end()
                    .gap_2()
                    .child(field(tr("SQL 编辑器字体"), &self.fields.font_family))
                    .child(font_menu)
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
            .child(setting_choices(
                tr("编辑器字号"),
                self.editor_font_size,
                &[
                    (10, "10"),
                    (11, "11"),
                    (12, "12"),
                    (13, "13"),
                    (14, "14"),
                    (15, "15"),
                    (16, "16"),
                    (17, "17"),
                    (18, "18"),
                ],
                |s, v| s.editor_font_size = v,
                window,
                cx,
            ))
            .child(setting_choices(
                tr("表格行高"),
                self.grid_row_height,
                &[(28, tr("紧凑")), (36, tr("标准")), (44, tr("宽松"))],
                |s, v| s.grid_row_height = v,
                window,
                cx,
            ))
            .child(rule().my_1())
            .child(div().font_medium().child(tr("SQL 格式化")))
            .child(setting_choices(
                tr("关键字"),
                u8::from(self.formatter_lowercase_keywords),
                &[(0, tr("大写")), (1, tr("小写"))],
                |s, v| s.formatter_lowercase_keywords = v > 0,
                window,
                cx,
            ))
            .child(setting_choices(
                tr("缩进"),
                self.formatter_indent_width,
                &[
                    (2, tr("2 个空格")),
                    (4, tr("4 个空格")),
                    (8, tr("8 个空格")),
                ],
                |s, v| s.formatter_indent_width = v,
                window,
                cx,
            ))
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

    fn start_recording(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        self.shortcut_capture = None;
        self.overlay_feedback = None;
        if let Some(handle) = &self.workspace_focus {
            w.focus(handle, cx);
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
                    candidate.insert(
                        SHORTCUTS[index].id.to_owned(),
                        key.unparse(OperatingSystem::Mac),
                    );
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
        self.shortcut_capture = Some((index, capture));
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

    fn shortcut_list(&self, cx: &mut Context<Self>) -> Div {
        let os = cx.platform_info().os;
        column().children(SHORTCUTS.iter().enumerate().map(|(i, entry)| {
            let recording = self
                .shortcut_capture
                .as_ref()
                .is_some_and(|(ix, _)| *ix == i);
            let customized = self.shortcut_draft.contains_key(entry.id);
            let label = if recording {
                tr("请按组合键").into()
            } else {
                entry.hint(&self.shortcut_draft, os)
            };
            row()
                .h(px(37.))
                .gap_2()
                .flex_shrink_0()
                .text_size(px(13.))
                .child(div().flex_1().child(tr(entry.label)))
                .child(
                    choice_chip(("record-shortcut", i), customized || recording)
                        .h(px(26.))
                        .min_w(px(85.))
                        .justify_center()
                        .bg(panel())
                        .border_1()
                        .border_color(line())
                        .font_medium()
                        .text_size(px(12.))
                        .when(recording, |d| d.border_color(accent()))
                        .child(label)
                        .on_click(cx.listener(move |s, _, w, cx| s.start_recording(i, w, cx))),
                )
                .child(div().w(px(30.)).when(customized, |d| {
                    d.child(
                        icon_btn(("reset-shortcut", i), I::RotateCcw, tr("恢复默认快捷键"))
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
        row()
            .rounded_b(px(FRAME_RADIUS - 1.))
            .border_t_1()
            .border_color(line())
            .px_4()
            .h(px(FOOTER_HEIGHT))
            .gap_2()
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

    pub(super) fn settings_dialog(
        &self,
        h: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let page = self.preferences_page;
        let message = (2..=4)
            .contains(&page)
            .then(|| self.settings_message())
            .flatten();
        let footer = page == 1 || message.is_some();
        // The footer takes its room from the page, so the window keeps its height on every page.
        let body = (h - 92.).clamp(394., 506.) - if footer { FOOTER_HEIGHT } else { 0. };
        let content = match page {
            1 => self.shortcut_list(cx),
            2 => column()
                .gap_3()
                .child(div().font_semibold().child(tr("连接配置")))
                .child(
                    div()
                        .text_xs()
                        .text_color(muted())
                        .child(tr("导出 TOML 仅包含连接信息，密码保留在本机系统凭据库中。")),
                )
                .child(
                    tool_row()
                        .child(tool("config-import", I::FileUp, tr("导入 TOML")).on_click(
                            cx.listener(|s, _, _, cx| s.choose_connection_import(false, cx)),
                        ))
                        .child(
                            tool("config-export", I::FileDown, tr("导出 TOML")).on_click(
                                cx.listener(|s, _, _, cx| s.choose_connection_export(false, cx)),
                            ),
                        ),
                )
                .child(
                    tool_row()
                        .child(
                            tool("ncx-import", I::FileUp, tr("导入 Navicat (.ncx)"))
                                .on_click(cx.listener(|s, _, _, cx| s.choose_ncx_import(cx))),
                        )
                        .child(
                            tool("ncx-export", I::FileDown, tr("导出 Navicat (.ncx)"))
                                .on_click(cx.listener(|s, _, _, cx| s.choose_ncx_export(cx))),
                        ),
                )
                .child(rule())
                .child(div().font_semibold().child(tr("加密同步")))
                .child(field(tr("同步口令"), &self.fields.connection_sync_passphrase).flex_none())
                .child(field(tr("本地同步目录"), &self.fields.connection_sync_folder).flex_none())
                .child(
                    tool_row()
                        .child(
                            tool("enable-sync", I::RefreshCw, tr("开启同步"))
                                .on_click(cx.listener(|s, _, _, cx| s.enable_auto_sync(cx))),
                        )
                        .child(
                            tool("disable-sync", I::CircleStop, tr("停止同步"))
                                .on_click(cx.listener(|s, _, _, cx| s.disable_auto_sync(cx))),
                        ),
                )
                .child(
                    tool_row()
                        .child(tool("bundle-import", I::FileUp, tr("导入加密包")).on_click(
                            cx.listener(|s, _, _, cx| s.choose_connection_import(true, cx)),
                        ))
                        .child(
                            tool("bundle-export", I::FileDown, tr("导出加密包")).on_click(
                                cx.listener(|s, _, _, cx| s.choose_connection_export(true, cx)),
                            ),
                        ),
                ),
            3 => column()
                .gap_3()
                .child(div().text_size(px(13.)).text_color(subtext()).child(tr(
                    "支持本机服务、兼容 OpenAI 的接口和 \
                     Anthropic。发送前可核对问题、SQL、表结构与历史消息。服务地址改变时，\
                     原密钥不会自动转用。",
                )))
                .children(
                    [
                        (tr("服务地址"), &self.fields.ai_endpoint),
                        (tr("模型"), &self.fields.ai_model),
                        (tr("API 密钥"), &self.fields.ai_api_key),
                    ]
                    .map(|(title, input)| field(title, input).flex_none()),
                )
                .child(div().text_xs().text_color(muted()).child(tr(
                    "远程服务留空时沿用此地址已保存的密钥；本机服务留空时不发送密钥。",
                )))
                .child(
                    row().child(
                        action_btn("save-ai", I::Check, tr("保存设置"))
                            .on_click(cx.listener(|s, _, w, cx| s.save_ai_settings(w, cx))),
                    ),
                ),
            4 => column()
                .gap_3()
                .child(
                    row().justify_between().child(tr("JavaScript 插件")).child(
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
                        .child(tr("加载前请确认插件要用的权限。只加载可信的插件。")),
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
                                .child(tr("在应用数据目录的 plugins 文件夹下添加含 \
                                           gpui-shell.json 的插件。")),
                        )
                    },
                )
                .when_some(self.plugin_manager_error.clone(), |c, e| {
                    c.child(div().text_color(danger()).child(e))
                })
                .children(self.plugin_catalog.iter().map(|plugin| {
                    let id = plugin.id.clone();
                    column()
                        .gap_2()
                        .child(rule())
                        .child(
                            div()
                                .font_medium()
                                .child(format!("{}  {}", plugin.name, plugin.version)),
                        )
                        .map(|item| match &plugin.manifest_error {
                            Some(error) => item
                                .child(div().text_xs().text_color(danger()).child(error.clone())),
                            None => {
                                item.child(plugin_access(&plugin.access))
                                    .children(plugin.load_error.clone().map(|error| {
                                        div().text_xs().text_color(danger()).child(error)
                                    }))
                                    .child(
                                        tool_row().child(
                                            tool(format!("load-{id}"), I::Puzzle, tr("加载插件"))
                                                .disabled(self.opened_plugins.contains(&id))
                                                .on_click(cx.listener(move |s, _, w, cx| {
                                                    s.load_plugin_panel(&id, w, cx)
                                                })),
                                        ),
                                    )
                            }
                        })
                })),
            5 => self.color_settings(cx),
            about::PAGE => self.about_page(cx),
            _ => self.display_settings(window, cx),
        };
        column()
            .w(px(686.))
            .child(self.modal_header(I::Settings2, tr("设置"), cx))
            .child(
                row()
                    .items_start()
                    .h(px(body))
                    .child({
                        let nav_y = motion::spring_px(
                            "settings-nav-y",
                            px(12.0 + page as f32 * 39.0),
                            window,
                            cx,
                        );
                        column()
                            .relative()
                            .w(px(168.))
                            .h_full()
                            .bg(panel())
                            .when(!footer, |nav| nav.rounded_bl(px(FRAME_RADIUS - 1.)))
                            .border_r_1()
                            .border_color(line())
                            .gap_1()
                            .p_3()
                            .child(
                                div()
                                    .absolute()
                                    .left(px(12.))
                                    .right(px(12.))
                                    .top(nav_y)
                                    .h(px(35.))
                                    .rounded(px(6.))
                                    .bg(selected()),
                            )
                            .children(PAGES.iter().enumerate().map(|(ix, (icon, name))| {
                                let t = motion::progress_bool(
                                    ("settings-nav", ix),
                                    page == ix,
                                    window,
                                    cx,
                                );
                                choice_chip(("settings-page", ix), page == ix)
                                    .relative()
                                    .h(px(35.))
                                    .gap_2()
                                    .text_color(motion::mix_rgba(subtext(), accent(), t))
                                    .child(glyph(*icon, 16.))
                                    .child(tr(name))
                                    .on_click(
                                        cx.listener(move |s, _, w, cx| s.preferences(ix, w, cx)),
                                    )
                            }))
                    })
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(motion::enter_surface(
                                ("settings-page-body", page),
                                content.p_5().overflow_y_scrollbar(),
                                window,
                                cx,
                            )),
                    ),
            )
            .when(page == 1, |d| d.child(self.shortcut_footer(cx)))
            .when_some(message, |d, message| {
                d.child(
                    row()
                        .h(px(FOOTER_HEIGHT))
                        .bg(panel())
                        .rounded_b(px(FRAME_RADIUS - 1.))
                        .border_t_1()
                        .border_color(line())
                        .px_5()
                        .child(div().flex_1().min_w_0().text_xs().text_color(muted()).map(
                            |note| {
                                let failed = reads_as_failure(&message);
                                let text = div().line_clamp(2).child(message);
                                note.child(if failed { failure_text(text) } else { text })
                            },
                        )),
                )
            })
    }

    /// What the last command on this settings page reported.
    fn settings_message(&self) -> Option<String> {
        self.overlay_feedback.clone().or_else(|| {
            let notice = self.notice.lock();
            (*notice != self.preferences_notice).then(|| notice.clone())
        })
    }
}

/// A setting with its name on the left edge and its control on the right edge.
fn setting_row(title: &'static str, control: impl IntoElement) -> Div {
    row()
        .justify_between()
        .gap_4()
        .text_size(px(13.))
        .child(title)
        .child(control)
}

fn setting_choices(
    title: &'static str,
    selected_value: u8,
    options: &[(u8, &'static str)],
    update: fn(&mut Workspace, u8),
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Div {
    let selected_ix = options
        .iter()
        .position(|&(value, _)| value == selected_value)
        .unwrap_or(0);
    let values = options.iter().map(|&(value, _)| value).collect::<Vec<_>>();
    setting_row(
        title,
        TabBar::new(title)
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
        return list.child(tr("不需要额外权限，只能读取当前结果"));
    }
    list.child(tr("加载后可以：")).children(
        lines
            .iter()
            .map(|line| div().text_color(warning()).child(format!("• {line}"))),
    )
}
