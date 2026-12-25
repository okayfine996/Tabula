//! File format and preset editor shared by import and delimited exports.
use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};

use super::*;
use crate::{
    config::exchange::{Binding, Library, Profile},
    export::StreamFormat,
    i18n::{by_locale, tf, tr},
    import::{FileOptions, FileSettings, FixedWidths, Format, TextEncoding},
    local_file::read_prefix,
};

#[derive(Clone, Debug)]
enum Target {
    Read {
        path: PathBuf,
        create: bool,
    },
    Write {
        /// The table to export as a whole. Otherwise the rows on screen are exported.
        table: Option<String>,
        /// The table that the rows on screen are a page of.
        page_of: Option<String>,
        format: StreamFormat,
    },
}

#[derive(Debug)]
pub(super) struct FileDialog {
    target: Target,
    profile: Profile,
    name: String,
    library: Library,
    fixed: bool,
    mapping: bool,
    initialize: bool,
    waiting: bool,
    confirm: Option<(String, bool)>,
    sample: Vec<u8>,
    request: Arc<()>,
}

impl FileDialog {
    pub(super) fn title(&self) -> &'static str {
        match &self.target {
            Target::Read { create: true, .. } => tr("从文件创建表"),
            Target::Read { .. } => tr("导入文件"),
            Target::Write { table: Some(_), .. } => tr("导出整张表"),
            Target::Write {
                page_of: Some(_), ..
            } => tr("导出当前页"),
            Target::Write { .. } => tr("导出当前结果"),
        }
    }

    pub(super) fn busy(&self) -> bool {
        self.waiting
    }

    fn writing(&self) -> bool {
        matches!(self.target, Target::Write { .. })
    }

    fn accepts(&self, p: &Profile) -> bool {
        if self.writing() {
            p.exportable()
        } else {
            p.format == self.profile.format
        }
    }

    pub(super) fn mapping_for(&self, source: &Path) -> Option<Profile> {
        (self.mapping
            && !self.profile.mapping.is_empty()
            && matches!(&self.target,Target::Read{path,create:false} if path==source))
        .then(|| self.profile.clone())
    }

    fn values(&self, fields: &fields::Fields, cx: &App) -> Result<Profile> {
        let mut profile = self.profile.clone();
        let opts = &mut profile.options;
        if self.fixed {
            let widths = fields.text_widths.read(cx).value();
            opts.fixed_widths = Some(widths.trim().parse()?);
            opts.delimiter = None;
            opts.quote = None;
        } else {
            opts.fixed_widths = None;
        }
        if matches!(profile.format, Format::Delimited | Format::Html) {
            let value = fields.text_null.read(cx).value().to_string();
            opts.null_text =
                (!value.is_empty() && !(self.writing() && opts.empty_null)).then_some(value);
        }
        if self.writing() {
            opts.skip = 0;
            opts.encoding = Some(TextEncoding::Utf8);
            profile.mapping.clear();
        } else if matches!(
            profile.format,
            Format::Delimited | Format::Html | Format::Workbook
        ) {
            let skip = fields.text_skip.read(cx).value();
            opts.skip = if skip.trim().is_empty() {
                0
            } else {
                skip.trim().parse().context(tr("跳过行数应为非负整数"))?
            };
        }
        if !self.mapping {
            profile.mapping.clear();
        }
        profile.validate()?;
        Ok(profile)
    }

    fn select(&mut self, name: String) {
        let Some(profile) = self.library.profiles.get(&name).filter(|p| self.accepts(p)) else {
            return;
        };
        let sheet = self.profile.options.sheet.clone();
        self.profile = profile.clone();
        self.profile.options.sheet = sheet;
        self.name = name;
        self.fixed = self.profile.options.fixed_widths.is_some();
        self.mapping = matches!(self.target, Target::Read { create: false, .. })
            && !self.profile.mapping.is_empty();
        self.confirm = None;
        self.initialize = true;
    }
}

impl Workspace {
    pub(super) fn start_file_import(
        &mut self,
        path: PathBuf,
        create: bool,
        cx: &mut Context<Self>,
    ) {
        match Format::path(&path) {
            Ok(format @ (Format::Delimited | Format::Html)) => {
                let mut options = FileOptions::default();
                if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
                    options.delimiter = match ext.to_ascii_lowercase().as_str() {
                        "tsv" | "tab" => Some(b'\t'),
                        "psv" => Some(b'|'),
                        _ => None,
                    };
                }
                self.configure_import(
                    path,
                    create,
                    FileSettings {
                        format,
                        options,
                        sheets: Vec::new(),
                    },
                    cx,
                );
            }
            _ if create => self.reload_import_table(path, Default::default(), cx),
            _ => self.map_import(path, None, Default::default(), cx),
        }
    }

    pub(super) fn configure_import(
        &mut self,
        path: PathBuf,
        create: bool,
        settings: FileSettings,
        cx: &mut Context<Self>,
    ) {
        let mapping = self
            .import_preview
            .as_ref()
            .filter(|p| !create && p.path == path)
            .map(|p| {
                p.source_data
                    .columns
                    .iter()
                    .zip(&p.mapping)
                    .map(|(source, target)| Binding {
                        source: source.clone(),
                        target: target.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let profile = Profile {
            format: settings.format,
            options: settings.options,
            mapping,
            bom: false,
            crlf: false,
        };
        self.open_file_dialog(Target::Read { path, create }, profile, cx);
    }

    pub(super) fn configure_export(
        &mut self,
        table: Option<String>,
        format: StreamFormat,
        cx: &mut Context<Self>,
    ) -> bool {
        if !matches!(
            format,
            StreamFormat::Csv | StreamFormat::Tsv | StreamFormat::Text
        ) {
            return false;
        }
        if table.is_none()
            && !self
                .results
                .lock()
                .get(self.selected_result)
                .is_some_and(|r| !r.columns.is_empty())
        {
            *self.notice.lock() = tr("请先运行查询或打开表格").into();
            cx.notify();
            return true;
        }
        let options = FileOptions {
            delimiter: Some(if format == StreamFormat::Csv {
                b','
            } else {
                b'\t'
            }),
            encoding: Some(TextEncoding::Utf8),
            null_text: Some("NULL".into()),
            ..Default::default()
        };
        let page_of = self
            .is_grid_tab()
            .then(|| self.selected_table.lock().clone())
            .flatten()
            .filter(|_| table.is_none());
        self.open_file_dialog(
            Target::Write {
                table,
                page_of,
                format,
            },
            Profile {
                format: Format::Delimited,
                options,
                mapping: Vec::new(),
                bom: false,
                crlf: false,
            },
            cx,
        );
        true
    }

    fn open_file_dialog(&mut self, target: Target, profile: Profile, cx: &mut Context<Self>) {
        let request = Arc::new(());
        let sample = match &target {
            Target::Read { path, .. } if profile.format == Format::Delimited => Some(path.clone()),
            _ => None,
        };
        let fixed = profile.options.fixed_widths.is_some()
            || sample
                .as_deref()
                .and_then(Path::extension)
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("fwf"));
        self.file_dialog = Some(FileDialog {
            request: request.clone(),
            target,
            fixed,
            mapping: !profile.mapping.is_empty(),
            profile,
            name: String::new(),
            library: Library::default(),
            initialize: true,
            waiting: true,
            confirm: None,
            sample: Vec::new(),
        });
        self.overlay_feedback = None;
        *self.notice.lock() = tr("正在读取文件选项…").into();
        cx.notify();
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let loaded = runtime
                .run_blocking(move || {
                    let bytes = sample
                        .map(|p| read_prefix(&p, 16 * 1024))
                        .transpose()?
                        .unwrap_or_default();
                    Ok((Library::load(), bytes))
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                let Some(form) = s
                    .file_dialog
                    .as_mut()
                    .filter(|d| Arc::ptr_eq(&d.request, &request))
                else {
                    return;
                };
                form.waiting = false;
                *s.notice.lock() = match loaded {
                    Ok((library, sample)) => {
                        form.sample = sample;
                        match library {
                            Ok(value) => {
                                form.library = value;
                                if form.writing() {
                                    tr("选择保存位置后才会写入文件。").into()
                                } else {
                                    tr("检查文件选项后，继续预览数据与字段映射。").into()
                                }
                            }
                            Err(e) => tf!(
                                "无法读取预设 · {e}",
                                "Cannot read presets · {e}",
                                e = error_text(&e)
                            ),
                        }
                    }
                    Err(e) => tf!(
                        "无法读取样例 · {e}",
                        "Cannot read the sample · {e}",
                        e = error_text(&e)
                    ),
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn prepare_file_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.file_dialog.as_mut().filter(|f| f.initialize) else {
            return;
        };
        form.initialize = false;
        let opts = &form.profile.options;
        for (input, value) in [
            (&self.fields.profile_name, form.name.clone()),
            (&self.fields.text_skip, opts.skip.to_string()),
            (
                &self.fields.text_widths,
                opts.fixed_widths
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default(),
            ),
            (
                &self.fields.text_null,
                opts.null_text.clone().unwrap_or_default(),
            ),
        ] {
            input.update(cx, |i, cx| i.set_value(value, w, cx));
        }
    }

    fn finish_file_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.overlay_feedback = None;
        if let Err(error) = self.submit_file(cx) {
            self.reject_options(error_text(&error), w, cx);
        }
        cx.notify()
    }

    /// Shows why the options cannot be used and puts the cursor in the field that is wrong.
    fn reject_options(&mut self, message: String, w: &mut Window, cx: &mut Context<Self>) {
        let widths = &self.fields.text_widths;
        let skip = &self.fields.text_skip;
        let is_fixed = self.file_dialog.as_ref().is_some_and(|form| form.fixed);
        let skipped = skip.read(cx).value();
        let wrong = if is_fixed
            && widths
                .read(cx)
                .value()
                .trim()
                .parse::<FixedWidths>()
                .is_err()
        {
            Some(widths)
        } else if !skipped.trim().is_empty() && skipped.trim().parse::<usize>().is_err() {
            Some(skip)
        } else {
            None
        };
        self.invalid_field = wrong.map(Entity::entity_id);
        if let Some(field) = wrong {
            let focus = field.read(cx).focus_handle(cx);
            w.focus(&focus, cx);
        }
        self.overlay_feedback = Some(message);
        cx.notify();
    }

    fn submit_file(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let form = self
            .file_dialog
            .as_ref()
            .context(tr("请重新打开文件选项"))?;
        ensure!(
            !form.waiting && !self.is_importing && !self.session.is_running,
            tr("请等待当前操作完成")
        );
        let profile = form.values(&self.fields, cx)?;
        match form.target.clone() {
            Target::Read { path, create: true } => {
                self.reload_import_table(path, profile.options, cx)
            }
            Target::Read {
                path,
                create: false,
            } => self.map_import(path, None, profile.options, cx),
            Target::Write { table, format, .. } => {
                let options = Some(profile.csv()?);
                self.file_dialog = None;
                if let Some(name) = table {
                    self.export_table_with(name, format, options, cx)
                } else {
                    self.export_result_with(format.extension(), options, cx)
                }
            }
        }
        Ok(())
    }

    fn change_profile(&mut self, remove: bool, w: &mut Window, cx: &mut Context<Self>) {
        let name = self.fields.profile_name.read(cx).value().trim().to_string();
        let Some(form) = self.file_dialog.as_mut().filter(|d| !d.waiting) else {
            return;
        };
        let old = form.library.profiles.get(&name).cloned();
        if name.is_empty() || remove && old.is_none() {
            *self.notice.lock() = tr("请填写预设名称，或从列表选择已有预设").into();
            cx.notify();
            return;
        }
        let next = if remove {
            None
        } else {
            match form.values(&self.fields, cx) {
                Ok(mut p) => {
                    p.options.sheet = None;
                    Some(p)
                }
                Err(e) => {
                    let message = tf!(
                        "预设未保存 · {e}",
                        "Preset not saved · {e}",
                        e = error_text(&e)
                    );
                    self.reject_options(message, w, cx);
                    return;
                }
            }
        };
        if old.is_some() && form.confirm.as_ref() != Some(&(name.clone(), remove)) {
            form.confirm = Some((name.clone(), remove));
            *self.notice.lock() = tf!(
                "再次点击确认{}「{name}」",
                "Click again to {} \"{name}\"",
                if remove { tr("移除") } else { tr("更新") }
            );
            cx.notify();
            return;
        }
        form.confirm = None;
        form.waiting = true;
        let request = form.request.clone();
        cx.notify();
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let key = name.clone();
            let result = runtime
                .run_blocking(move || Library::save(&key, old.as_ref(), next))
                .await;
            let _ = this.update(cx, |s, cx| {
                let Some(form) = s
                    .file_dialog
                    .as_mut()
                    .filter(|f| Arc::ptr_eq(&f.request, &request))
                else {
                    return;
                };
                form.waiting = false;
                *s.notice.lock() = match result {
                    Ok(library) => {
                        form.library = library;
                        form.name = if remove { String::new() } else { name.clone() };
                        tf!(
                            "已{}预设「{name}」",
                            "Done: {} preset \"{name}\"",
                            if remove { tr("移除") } else { tr("保存") }
                        )
                    }
                    Err(e) => tf!(
                        "无法更改预设 · {e}",
                        "Cannot change the preset · {e}",
                        e = error_text(&e)
                    ),
                };
                cx.notify();
            });
        })
        .detach();
    }
}

// Keep primary actions visible even with a long preview or a small window.
pub(super) fn with_actions(height: f32, body: Div, actions: Div) -> Div {
    column()
        .gap_3()
        .child(
            div()
                .max_h(px((height - 232.).max(120.)))
                .overflow_y_scrollbar()
                .child(body),
        )
        .child(actions.flex_shrink_0())
}

fn group(label: &'static str) -> Div {
    row().gap_3().child(
        div()
            .w(px(by_locale(74., 98.)))
            .flex_shrink_0()
            .text_color(subtext())
            .child(label),
    )
}

fn edit(state: &mut Workspace, cx: &mut Context<Workspace>, apply: impl FnOnce(&mut FileDialog)) {
    if let Some(form) = state
        .file_dialog
        .as_mut()
        .filter(|d| !d.waiting && !state.is_importing)
    {
        form.confirm = None;
        apply(form);
        state.overlay_feedback = None;
        cx.notify();
    }
}

fn switch(
    id: &'static str,
    label: &'static str,
    active: bool,
    cx: &mut Context<Workspace>,
    apply: fn(&mut FileDialog),
) -> Stateful<Div> {
    check_chip(id, label, active).on_click(cx.listener(move |s, _, _, cx| edit(s, cx, apply)))
}

fn choices<T: Copy + 'static>(
    id: &'static str,
    label: &str,
    values: Vec<(String, T, bool)>,
    cx: &Context<Workspace>,
    apply: fn(&mut FileDialog, T),
) -> impl IntoElement + use<T> {
    let owner = cx.entity();
    Button::new(id)
        .small()
        .h(px(30.))
        .label(label.to_owned())
        .dropdown_caret(true)
        .dropdown_menu(move |mut menu, _, _| {
            for (name, value, selected) in &values {
                let value = *value;
                menu = menu.item(
                    option_item(&owner, name.clone(), move |s, _, cx| {
                        edit(s, cx, |form| apply(form, value))
                    })
                    .checked(*selected),
                );
            }
            menu
        })
}

impl Workspace {
    fn preset_bar(&self, form: &FileDialog, cx: &mut Context<Self>) -> Div {
        let owner = cx.entity();
        let names = form
            .library
            .profiles
            .iter()
            .filter(|(_, p)| form.accepts(p))
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        let name = self.fields.profile_name.read(cx).value().trim().to_owned();
        let can_remove = form.library.profiles.contains_key(&name);
        let selected = form.name.clone();
        let disabled = form.waiting || self.is_importing;
        let confirm = form
            .confirm
            .as_ref()
            .filter(|(key, _)| key == &name)
            .map(|(_, remove)| *remove);
        group(tr("文件预设"))
            .child(
                Button::new("file-presets")
                    .small()
                    .h(px(30.))
                    .label(tf!("载入预设 ({})", "Load preset ({})", names.len()))
                    .dropdown_caret(true)
                    .disabled(disabled || names.is_empty())
                    .dropdown_menu(move |mut menu, _, _| {
                        menu = menu.max_h(px(300.)).scrollable(true);
                        for name in &names {
                            let key = name.clone();
                            menu = menu.item(
                                option_item(&owner, name.clone(), move |s, _, cx| {
                                    edit(s, cx, |d| d.select(key.clone()))
                                })
                                .checked(name == &selected),
                            );
                        }
                        menu
                    }),
            )
            .child(
                div().flex_1().min_w_0().child(
                    text_field(&self.fields.profile_name)
                        .aria_label(tr("预设名称"))
                        .disabled(disabled),
                ),
            )
            .child(
                tool(
                    "save-file-profile",
                    I::Save,
                    if confirm == Some(false) {
                        tr("确认更新")
                    } else if can_remove {
                        tr("更新预设")
                    } else {
                        tr("保存预设")
                    },
                )
                .disabled(disabled || name.is_empty())
                .on_click(cx.listener(|s, _, w, cx| s.change_profile(false, w, cx))),
            )
            .child(
                tool(
                    "delete-file-profile",
                    I::Trash,
                    if confirm == Some(true) {
                        tr("确认移除")
                    } else {
                        tr("移除")
                    },
                )
                .when(confirm == Some(true), |b| b.text_color(danger()))
                .disabled(disabled || !can_remove)
                .on_click(cx.listener(|s, _, w, cx| s.change_profile(true, w, cx))),
            )
    }

    fn input_format(&self, form: &FileDialog, cx: &mut Context<Self>) -> Div {
        let opts = &form.profile.options;
        let mut body = column().gap_2();
        if form.writing() {
            body = body.child(
                group(tr("输出格式"))
                    .child(div().text_color(ink()).font_medium().child("UTF-8"))
                    .child(switch(
                        "file-bom",
                        tr("添加 BOM"),
                        form.profile.bom,
                        cx,
                        |d| d.profile.bom = !d.profile.bom,
                    ))
                    .child(switch(
                        "file-crlf",
                        tr("Windows 换行"),
                        form.profile.crlf,
                        cx,
                        |d| d.profile.crlf = !d.profile.crlf,
                    )),
            );
        } else if matches!(
            form.profile.format,
            Format::Html
                | Format::Delimited
                | Format::Json
                | Format::JsonLines
                | Format::Xml
                | Format::Dbf
        ) {
            let mut enc = vec![(tr("自动识别").to_owned(), None, opts.encoding.is_none())];
            enc.extend(
                TextEncoding::ALL
                    .iter()
                    .copied()
                    .filter(|v| {
                        form.profile.format != Format::Dbf
                            || !matches!(v, TextEncoding::Utf16Le | TextEncoding::Utf16Be)
                    })
                    .map(|v| (v.label().to_owned(), Some(v), opts.encoding == Some(v))),
            );
            let select = choices(
                "file-mode-encoding",
                opts.encoding.map_or(tr("自动识别"), TextEncoding::label),
                enc,
                cx,
                |d, v| d.profile.options.encoding = v,
            );
            let mut bar = group(tr("文本编码")).child(select);
            if form.profile.format == Format::Delimited {
                bar = bar.child(separator()).children(
                    [
                        ("file-split", tr("分隔符"), false),
                        ("file-fixed", tr("定宽"), true),
                    ]
                    .map(|(id, label, fixed)| {
                        choice_chip(id, form.fixed == fixed)
                            .h(px(30.))
                            .border_1()
                            .border_color(line())
                            .child(label)
                            .on_click(
                                cx.listener(move |s, _, _, cx| edit(s, cx, |d| d.fixed = fixed)),
                            )
                    }),
                );
            }
            body = body.child(bar);
        }
        if form.profile.format == Format::Delimited {
            body = body.child(self.delimited_fields(form, cx));
        }
        if matches!(
            form.profile.format,
            Format::Delimited | Format::Html | Format::Workbook
        ) {
            let mut bar = group(tr("数据行")).child(switch(
                "file-header",
                if form.writing() {
                    tr("首行写入列名")
                } else {
                    tr("首行是列名")
                },
                !opts.no_header,
                cx,
                |d| d.profile.options.no_header = !d.profile.options.no_header,
            ));
            if !form.writing() {
                bar = bar
                    .child(div().text_color(muted()).child(tr("跳过前")))
                    .child(div().w(px(70.)).child(rejected(
                        text_field(&self.fields.text_skip).aria_label(tr("跳过行数")),
                        self.field_to_mark() == Some(self.fields.text_skip.entity_id()),
                    )))
                    .child(div().text_color(muted()).child(tr("行")));
            }
            if matches!(form.target, Target::Read { create: false, .. })
                && !form.profile.mapping.is_empty()
            {
                bar = bar.child(switch(
                    "file-apply-mapping",
                    tr("套用字段映射"),
                    form.mapping,
                    cx,
                    |d| d.mapping = !d.mapping,
                ));
            }
            body = body.child(bar);
        }
        if matches!(form.profile.format, Format::Delimited | Format::Html) {
            body = body.child(
                group(tr("空值处理"))
                    .child(switch(
                        "file-empty",
                        if form.writing() {
                            tr("NULL 输出为空")
                        } else {
                            tr("空字段转 NULL")
                        },
                        opts.empty_null,
                        cx,
                        |d| d.profile.options.empty_null = !d.profile.options.empty_null,
                    ))
                    .child(div().text_color(muted()).child(tr("NULL 标记")))
                    .child(
                        div().flex_1().child(
                            text_field(&self.fields.text_null)
                                .aria_label(tr("NULL 标记"))
                                .disabled(opts.empty_null && form.writing()),
                        ),
                    ),
            );
        }
        body
    }

    fn delimited_fields(&self, form: &FileDialog, cx: &mut Context<Self>) -> Div {
        if form.fixed {
            return group(tr("每列宽度"))
                .child(div().flex_1().child(rejected(
                    text_field(&self.fields.text_widths).aria_label(tr("每列字符数")),
                    self.field_to_mark() == Some(self.fields.text_widths.entity_id()),
                )))
                .child(
                    div()
                        .text_xs()
                        .text_color(muted())
                        .child(tr("按字符计数，末列 * 表示剩余文本")),
                );
        }
        let opts = &form.profile.options;
        let mut delimiters = Vec::new();
        if !form.writing() {
            delimiters.push((tr("自动识别").into(), None, opts.delimiter.is_none()));
        }
        delimiters.extend(
            import::DELIMITERS
                .iter()
                .map(|&(d, label)| (tr(label).to_owned(), Some(d), opts.delimiter == Some(d))),
        );
        let label = delimiters
            .iter()
            .find(|(_, _, selected)| *selected)
            .map(|(s, _, _)| s.clone())
            .unwrap_or_else(|| tr("分隔符").into());
        let delim = choices("file-dsv-delim", &label, delimiters, cx, |d, value| {
            d.profile.options.delimiter = value
        });
        let single = opts.quote == Some(b'\'');
        let quote = choices(
            "file-dsv-quote",
            if single {
                tr("单引号")
            } else {
                tr("双引号")
            },
            vec![
                (tr("双引号").into(), b'"', !single),
                (tr("单引号").into(), b'\'', single),
            ],
            cx,
            |d, value| d.profile.options.quote = Some(value),
        );
        group(tr("分隔符"))
            .child(delim)
            .child(div().text_color(muted()).child(tr("字段引号")))
            .child(quote)
    }

    fn file_sample(&self, form: &FileDialog, height: f32, cx: &App) -> Div {
        let enc = form
            .profile
            .options
            .encoding
            .unwrap_or_else(|| TextEncoding::detect(&form.sample, true));
        let (sample, _) = enc.encoding().decode_without_bom_handling(&form.sample);
        let first = self
            .fields
            .text_skip
            .read(cx)
            .value()
            .trim()
            .parse::<usize>()
            .unwrap_or_default()
            .min(1_000_000);
        let mut area = column()
            .rounded_md()
            .bg(panel())
            .border_1()
            .border_color(line())
            .p_2()
            .gap_1()
            .text_xs();
        area = area.child(
            row()
                .gap_2()
                .child(div().text_color(muted()).child(tr("原始样例")))
                .child(div().text_color(accent()).child(enc.label())),
        );
        let widths = self
            .fields
            .text_widths
            .read(cx)
            .value()
            .trim()
            .parse::<FixedWidths>()
            .ok();
        for (index, text) in sample
            .trim_start_matches('\u{feff}')
            .lines()
            .take(if height < 640. { 3 } else { 4 })
            .enumerate()
        {
            let line_no = index.saturating_add(1);
            let mut line = row()
                .gap_2()
                .font_family(mono_font())
                .text_color(if index < first { muted() } else { ink() })
                .child(
                    div()
                        .w(px(27.))
                        .text_right()
                        .text_color(muted())
                        .child(line_no.to_string()),
                );
            if form.fixed
                && index >= first
                && let Some(widths) = &widths
            {
                match widths.preview(text) {
                    Ok(cols) => {
                        for (i, value) in cols.into_iter().take(12).enumerate() {
                            line = line.child(
                                div()
                                    .truncate()
                                    .max_w(px(175.))
                                    .px_1()
                                    .rounded_sm()
                                    .bg(if i % 2 == 0 { selected() } else { paper() })
                                    .child(if value.is_empty() {
                                        "∅".into()
                                    } else {
                                        value
                                    }),
                            );
                        }
                    }
                    Err(_) => {
                        line = line
                            .child(div().text_color(warning()).child(tr("宽度不符")))
                            .child(div().truncate().child(text.to_string()))
                    }
                }
            } else {
                line = line.child(
                    div().truncate().child(
                        text.chars()
                            .take(256)
                            .collect::<String>()
                            .replace('\t', "  →  "),
                    ),
                );
            }
            area = area.child(line);
        }
        area
    }

    pub(super) fn file_dialog_body(
        &self,
        form: &FileDialog,
        height: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let title = match &form.target {
            Target::Read { path, .. } => path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            Target::Write {
                table,
                page_of,
                format,
            } => format!(
                "{}  ·  {}",
                table
                    .as_deref()
                    .or(page_of.as_deref())
                    .unwrap_or(tr("查询结果")),
                format.label()
            ),
        };
        let busy = form.waiting || self.is_importing || self.session.is_running;
        let primary = if form.writing() {
            tr("选择保存位置…")
        } else {
            tr("预览数据")
        };
        let body = column()
            .gap_2()
            .text_size(px(13.))
            .text_color(ink())
            .child(
                row()
                    .gap_2()
                    .child(
                        glyph(
                            if form.writing() {
                                I::FileDown
                            } else {
                                I::FileUp
                            },
                            16.,
                        )
                        .text_color(accent()),
                    )
                    .child(div().font_medium().truncate().child(title)),
            )
            .child(self.preset_bar(form, cx))
            .child(rule())
            .child(self.input_format(form, cx))
            .when(!form.sample.is_empty(), |v| {
                v.child(self.file_sample(form, height, cx))
            });
        with_actions(
            height,
            body,
            row()
                .gap_2()
                .justify_end()
                .child(
                    Button::new("file-back")
                        .small()
                        .ghost()
                        .label(tr("取消"))
                        .disabled(busy)
                        .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
                )
                .child(
                    action_btn("file-continue", I::ArrowRight, primary)
                        .disabled(busy)
                        .on_click(cx.listener(|s, _, w, cx| s.finish_file_dialog(w, cx))),
                ),
        )
    }
}
