//! Controls shared by the general, editor and formatting sections.
use super::*;
use crate::i18n::set_current;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Appearance {
    System,
    Light,
    Dark,
}

impl DisplaySetting {
    const fn key(self) -> &'static str {
        match self {
            Self::Theme => "theme",
            Self::Motion => "motion",
            Self::Language => "language",
            Self::Font => "font-family",
            Self::FontSize => "font-size",
            Self::RowHeight => "row-height",
            Self::Vim => "vim-mode",
            Self::Keywords => "formatter-keywords",
            Self::Indent => "formatter-indent",
        }
    }

    fn help(self) -> &'static str {
        match self {
            Self::Theme => by_locale(
                "选择浅色或深色主题，也可以随系统外观自动切换。",
                "Use a light or dark theme, or follow your system appearance.",
            ),
            Self::Motion => by_locale(
                "减少窗口和面板切换时的动画，或跟随系统的减弱动态效果设置。",
                "Reduce animations when switching panels, or follow your system’s motion \
                 preference.",
            ),
            Self::Language => by_locale(
                "选择菜单、设置和工作区使用的语言。",
                "Choose the language for menus, settings and the workspace.",
            ),
            Self::Font => by_locale(
                "选择 SQL 编辑器和代码片段使用的字体。",
                "Choose the font for the SQL editor and code snippets.",
            ),
            Self::FontSize => by_locale(
                "设置 SQL 编辑器的文字大小，单位为像素。",
                "Set the text size in the SQL editor, in pixels.",
            ),
            Self::RowHeight => by_locale(
                "调整查询结果和数据表的行高。",
                "Set the row height in query results and tables.",
            ),
            Self::Vim => by_locale(
                "在 SQL 编辑器中使用 Vim 模式和快捷键。",
                "Use Vim modes and key bindings in the SQL editor.",
            ),
            Self::Keywords => by_locale(
                "格式化 SQL 时将关键字转为大写或小写。",
                "Convert SQL keywords to uppercase or lowercase when formatting.",
            ),
            Self::Indent => by_locale(
                "设置格式化 SQL 时每级缩进的空格数。",
                "Choose how many spaces to use for each level of indentation.",
            ),
        }
    }
}

/// Use the same trigger for short choices and the system font menu.
pub(in crate::ui) fn menu_button(
    id: impl Into<ElementId>,
    title: &'static str,
    value: impl Into<SharedString>,
) -> Button {
    let value = value.into();
    Button::new(id)
        .small()
        .h_7()
        .px_2()
        .max_w(rems(12.))
        .text_sm()
        .accessibility_label(format!("{title} {value}"))
        .child(
            row()
                .min_w_0()
                .gap_1p5()
                .child(div().truncate().child(value))
                .child(glyph(I::ChevronsUpDown, 13.).text_color(muted())),
        )
}

fn reset_button(
    field: DisplaySetting,
    cx: &Context<Workspace>,
    reset: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> AnyElement {
    let label = field.label();
    let hint = tf!("恢复“{label}”的默认值", "Reset {label} to default");
    Button::new(format!("reset-{}", field.key()))
        .ghost()
        .xsmall()
        .size(rems(1.3125))
        .p_0()
        .accessibility_label(hint.clone())
        .tooltip(hint)
        .child(glyph(I::RotateCcw, 12.).text_color(muted()))
        .on_click(cx.listener(move |s, _, w, cx| {
            reset(s, w, cx);
            let focus = if field == DisplaySetting::Font {
                &s.settings_ui.font_focus
            } else {
                &s.settings_ui.content_focus
            };
            w.focus(focus, cx);
        }))
        .into_any_element()
}

fn choice<T: Copy + Eq + 'static, const N: usize>(
    field: DisplaySetting,
    value: T,
    default: T,
    choices: [(T, &'static str); N],
    apply: fn(&mut Workspace, T, &mut Window, &mut Context<Workspace>),
    cx: &Context<Workspace>,
) -> Div {
    let owner = cx.entity();
    let label = choices
        .iter()
        .find(|(v, _)| *v == value)
        .map_or_else(|| by_locale("自定义", "Custom"), |(_, label)| *label);
    let update = move |s: &mut Workspace, v: T, w: &mut Window, cx: &mut Context<Workspace>| {
        apply(s, v, w, cx);
        s.save_display_settings(s.follow_system_theme, tr("无法保存外观设置"), cx);
        cx.notify();
    };
    let reset = (value != default)
        .then(|| reset_button(field, cx, move |s, w, cx| update(s, default, w, cx)));
    let control = menu_button(format!("pref-{}", field.key()), field.label(), label)
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, w, _| {
            let menu = menu.min_w(rems(8.).to_pixels(w.rem_size()));
            choices.iter().fold(menu, |menu, &(candidate, name)| {
                menu.item(
                    option_item(&owner, name, move |s, w, cx| update(s, candidate, w, cx))
                        .checked(value == candidate),
                )
            })
        });
    setting_item(field.label(), field.help(), reset, control)
}

impl Workspace {
    pub(super) fn display_settings(&self, cx: &Context<Self>) -> Div {
        let fields = &self.settings_ui.search.display;
        let defaults = AppSettings::default();
        let mut page = column().gap_5();
        for section in page_subsections(0) {
            if !self.settings_ui.shows(section.id) {
                continue;
            }
            let mut group = column()
                .flex_shrink_0()
                .child(section_header(section.label()));
            for field in DisplaySetting::in_section(section.id) {
                if !fields.contains(&field) {
                    continue;
                }
                group = group.child(self.display_field(field, &defaults, cx));
                if field == DisplaySetting::Font
                    && self.settings_ui.page.font == FontEditor::MissingFont
                {
                    let message = tr("未找到该字体，请从下拉列表中选择已安装的字体");
                    group = group.child(div().pt_1().child(settings_error("font-error", message)));
                }
            }
            page = page.child(group);
        }
        page
    }

    fn display_field(
        &self,
        field: DisplaySetting,
        defaults: &AppSettings,
        cx: &Context<Self>,
    ) -> Div {
        match field {
            DisplaySetting::Theme => choice(
                field,
                if self.follow_system_theme {
                    Appearance::System
                } else if self.light_theme {
                    Appearance::Light
                } else {
                    Appearance::Dark
                },
                Appearance::System,
                [
                    (Appearance::System, tr("跟随系统")),
                    (Appearance::Light, tr("浅色")),
                    (Appearance::Dark, tr("深色")),
                ],
                |s, value, w, cx| {
                    s.follow_system_theme = value == Appearance::System;
                    s.light_theme = match value {
                        Appearance::System => matches!(
                            w.appearance(),
                            WindowAppearance::Light | WindowAppearance::VibrantLight
                        ),
                        Appearance::Light => true,
                        Appearance::Dark => false,
                    };
                    apply_theme(s.light_theme, cx);
                },
                cx,
            ),
            DisplaySetting::Motion => choice(
                field,
                self.settings_snapshot.motion,
                defaults.motion,
                [
                    (MotionPreference::System, tr("跟随系统")),
                    (MotionPreference::Standard, tr("标准")),
                    (MotionPreference::Reduced, tr("减弱")),
                ],
                |s, value, _, cx| {
                    s.settings_snapshot.motion = value;
                    motion::apply_motion_preference(value, cx);
                },
                cx,
            ),
            DisplaySetting::Language => choice(
                field,
                self.settings_snapshot.locale,
                defaults.locale,
                Locale::ALL.map(|locale| (locale, locale.label())),
                Self::change_language,
                cx,
            ),
            DisplaySetting::Font => self.font_setting(cx),
            DisplaySetting::FontSize => choice(
                field,
                self.editor_font_size,
                defaults.editor_font_size,
                [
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
                |s, v, _, _| s.editor_font_size = v,
                cx,
            ),
            DisplaySetting::RowHeight => choice(
                field,
                self.grid_row_height,
                DEFAULT_GRID_ROW_HEIGHT,
                [(28, tr("紧凑")), (36, tr("标准")), (44, tr("宽松"))],
                |s, v, _, _| s.grid_row_height = v,
                cx,
            ),
            DisplaySetting::Vim => {
                let reset = (self.vim_mode_enabled != defaults.vim_mode_enabled)
                    .then(|| reset_button(field, cx, |s, _, cx| s.toggle_vim(cx)));
                setting_item(
                    field.label(),
                    field.help(),
                    reset,
                    Switch::new("pref-vim-mode")
                        .accessibility_label(field.label())
                        .checked(self.vim_mode_enabled)
                        .on_click(cx.listener(|s, _, _, cx| s.toggle_vim(cx))),
                )
            }
            DisplaySetting::Keywords => choice(
                field,
                self.formatter_lowercase_keywords,
                defaults.formatter_lowercase_keywords,
                [(false, tr("大写")), (true, tr("小写"))],
                |s, v, _, _| s.formatter_lowercase_keywords = v,
                cx,
            ),
            DisplaySetting::Indent => choice(
                field,
                self.formatter_indent_width,
                defaults.formatter_indent_width,
                [
                    (2, tr("2 个空格")),
                    (4, tr("4 个空格")),
                    (8, tr("8 个空格")),
                ],
                |s, v, _, _| s.formatter_indent_width = v,
                cx,
            ),
        }
    }

    fn change_language(&mut self, locale: Locale, w: &mut Window, cx: &mut Context<Self>) {
        self.settings_snapshot.locale = locale;
        set_current(locale);
        #[cfg(target_os = "macos")]
        crate::app_menu::refresh(cx);
        self.fields.settings_search.update(cx, |s, cx| {
            s.set_placeholder(by_locale("搜索设置…", "Search settings…"), w, cx);
        });
        w.set_window_title(by_locale("Tabula — 设置", "Tabula — Settings"));
        self.with_workspace_window(cx, Self::translate_demo);
        cx.refresh_windows();
    }

    fn font_setting(&self, cx: &Context<Self>) -> Div {
        let field = DisplaySetting::Font;
        let default = self.editor_font_family.eq_ignore_ascii_case("monospace")
            || self
                .editor_font_family
                .eq_ignore_ascii_case(mono_font().as_ref());
        let reset = (!default).then(|| {
            reset_button(field, cx, |s, _, cx| {
                s.apply_editor_font_family("monospace".to_owned(), cx);
            })
        });
        let active = self.editor_font_family.clone();
        let label = if default {
            mono_font()
        } else {
            active.clone().into()
        };
        let owner = cx.entity();
        let menu = menu_button("choose-font", field.label(), label)
            .track_focus(&self.settings_ui.font_focus)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, w, cx| {
                menu = menu
                    .min_w(rems(12.).to_pixels(w.rem_size()))
                    .max_h(rems(17.).to_pixels(w.rem_size()))
                    .scrollable(true);
                menu = menu.item(
                    option_item(
                        &owner,
                        tf!("默认 · {}", "Default · {}", mono_font()),
                        |s, _, cx| {
                            s.apply_editor_font_family("monospace".to_owned(), cx);
                        },
                    )
                    .checked(default),
                );
                for name in [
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
                    let checked = name == active;
                    menu = menu.item(
                        option_item(&owner, name.clone(), move |s, _, cx| {
                            s.apply_editor_font_family(name.clone(), cx);
                        })
                        .checked(checked),
                    );
                }
                menu.separator().item(option_item(
                    &owner,
                    by_locale("输入字体名称…", "Enter font name…"),
                    |s, w, cx| {
                        s.settings_ui.page.font = FontEditor::Editing;
                        s.fields.font_family.update(cx, |field, cx| {
                            field.set_value(s.editor_font_family.clone(), w, cx);
                            field.select_all(w, cx);
                        });
                        w.focus(&s.fields.font_family.focus_handle(cx), cx);
                        cx.notify();
                    },
                ))
            });
        let mut control = row().gap_1();
        if self.settings_ui.page.font != FontEditor::Menu {
            control = control
                .child(
                    div()
                        .w(rems(8.5))
                        .on_key_down(cx.listener(Self::font_key_down))
                        .child(
                            Input::new(&self.fields.font_family)
                                .small()
                                .aria_label(field.label()),
                        ),
                )
                .child(
                    icon_btn("apply-font", I::Check, by_locale("应用字体", "Apply font"))
                        .on_click(cx.listener(|s, _, w, cx| s.apply_typed_font(w, cx))),
                )
                .child(
                    icon_btn(
                        "cancel-font",
                        I::X,
                        by_locale("取消字体编辑", "Cancel font edit"),
                    )
                    .on_click(cx.listener(|s, _, w, cx| s.cancel_typed_font(w, cx))),
                );
        } else {
            control = control.child(menu);
        }
        setting_item(field.label(), field.help(), reset, control)
    }

    fn font_key_down(&mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if w.default_prevented() {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => self.apply_typed_font(w, cx),
            "escape" => self.cancel_typed_font(w, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn apply_typed_font(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let name = self.fields.font_family.read(cx).value().to_string();
        self.apply_editor_font_family(name, cx);
        if self.settings_ui.page.font != FontEditor::Menu {
            w.focus(&self.fields.font_family.focus_handle(cx), cx);
        } else {
            w.focus(&self.settings_ui.font_focus, cx);
        }
    }

    fn cancel_typed_font(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.settings_ui.page.font = FontEditor::Menu;
        w.focus(&self.settings_ui.font_focus, cx);
        cx.notify();
    }
}
