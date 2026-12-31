//! Follow the active document, from a table definition or result outline to a single cell. A page
//! of binary or long UTF-8 text is rendered on demand. Copy and Save always read the original
//! value, never the preview.
use super::*;
use crate::{
    i18n::{count_text, english_unit, tf, tr},
    local_file::write_atomic,
};
pub(super) mod columns;
mod content;
pub(super) mod context;
pub(super) mod detail;
mod files;
pub(super) mod picture;
mod schema;
mod structured;
pub(super) mod symbols;
use std::{borrow::Cow, path::Path};

const BYTES_PER_PAGE: usize = 1024;
const TEXT_PER_PAGE: usize = 8192;

fn page(value: &DbValue, index: usize) -> (Cow<'_, DbValue>, usize, usize) {
    match value {
        DbValue::Bytes(bytes) => {
            let pages = bytes.len().div_ceil(BYTES_PER_PAGE).max(1);
            let start = index.min(pages - 1) * BYTES_PER_PAGE;
            let end = (start + BYTES_PER_PAGE).min(bytes.len());
            let current = if pages == 1 {
                Cow::Borrowed(value)
            } else {
                Cow::Owned(DbValue::Bytes(bytes[start..end].to_vec()))
            };
            (current, bytes.len(), pages)
        }
        DbValue::Text(raw) | DbValue::Json(raw) | DbValue::DateTime(raw) => {
            let pages = raw.len().div_ceil(TEXT_PER_PAGE).max(1);
            let offset = index.min(pages - 1) * TEXT_PER_PAGE;
            let start = raw.floor_char_boundary(offset);
            let end = raw.floor_char_boundary((offset + TEXT_PER_PAGE).min(raw.len()));
            let current = if pages == 1 {
                Cow::Borrowed(value)
            } else {
                Cow::Owned(DbValue::Text(raw[start..end].into()))
            };
            (current, raw.len(), pages)
        }
        _ => (Cow::Borrowed(value), value.display().len(), 1),
    }
}

fn write_cell(path: &Path, value: &DbValue) -> anyhow::Result<()> {
    match value {
        DbValue::Bytes(bytes) => write_atomic(path, bytes),
        DbValue::Text(s) | DbValue::Json(s) | DbValue::DateTime(s) => {
            write_atomic(path, s.as_bytes())
        }
        other => write_atomic(path, other.display().as_bytes()),
    }
}

impl Workspace {
    fn save_selected_cell(&self, cx: &mut Context<Self>) {
        let Some(pick) = self.selected_cell.clone() else {
            return;
        };
        self.save_cell(pick, cx);
    }

    fn save_cell(&self, pick: GridPick, cx: &mut Context<Self>) {
        let file = match &pick.values.values()[pick.col] {
            DbValue::Json(_) => "value.json",
            DbValue::Bytes(v) if v.starts_with(b"\x89PNG\r\n\x1a\n") => "image.png",
            DbValue::Bytes(v) if v.starts_with(b"\xff\xd8\xff") => "image.jpg",
            DbValue::Bytes(_) => "value.bin",
            _ => "value.txt",
        };
        let choice = cx.prompt_for_new_path(Path::new("."), Some(file));
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = async {
                let Some(path) = choice.await?? else {
                    return Ok(None);
                };
                let destination = path.clone();
                runtime
                    .run_blocking(move || write_cell(&destination, &pick.values.values()[pick.col]))
                    .await?;
                Ok::<_, anyhow::Error>(Some(path))
            }
            .await;
            let _ = this.update(cx, |s, cx| {
                *s.notice.lock() = match result {
                    Ok(Some(path)) => tf!("已保存单元格 · {}", "Cell saved · {}", path.display()),
                    Ok(None) => return,
                    Err(e) => tf!("保存失败 · {e}", "Could not save · {e}", e = error_text(&e)),
                };
                cx.notify();
            });
        })
        .detach();
    }
}

impl DockBasePanel for CellInspectorDockPanel {
    fn panel_name(&self) -> &'static str {
        "cell_inspector"
    }
    fn closable(&self, _: &App) -> bool {
        false
    }
    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(self.panel_name())
    }
}
impl DockPanel for CellInspectorDockPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some(tr("检查器").into())
    }
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        dock_title(I::PanelRight, tr("检查器")).when_some(self.locked.as_ref(), |bar, lock| {
            bar.child(
                div()
                    .id("inspector-source")
                    .test_support()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(subtext())
                    .aria_label(lock.source.clone())
                    .child(lock.source.clone()),
            )
        })
    }
    fn toolbar_buttons(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<Vec<Button>> {
        Some(self.context_buttons(cx))
    }
    fn title_bar(&self, _: &App) -> bool {
        true
    }
    fn inner_padding(&self, _: &App) -> bool {
        false
    }
    fn zoom_control(&self, _: &App) -> Option<gpui_kit::component::dock::PanelControl> {
        None
    }
}
impl EventEmitter<PanelEvent> for CellInspectorDockPanel {}
impl Focusable for CellInspectorDockPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl Render for CellInspectorDockPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let locked = self.locked.is_some();
        let snapshot = self.current_snapshot(cx);
        let pick = match snapshot.as_deref() {
            Some(context::Snapshot::Cell(cell, revision, implicit)) => {
                Some((cell.clone(), *revision, false, false, *implicit, None))
            }
            Some(_) => None,
            None => self
                .workspace
                .read_with(cx, |s, _| {
                    let cell = s.selected_cell.as_ref()?;
                    let field = cell.columns.get(cell.col)?;
                    let editable = s.grid_query
                        && !s.grid_is_read_only()
                        && !s.staged_row_deletions.contains_key(&cell.row)
                        && !s.is_importing
                        && !s.session.is_running
                        && s.editing_cell.is_none()
                        && s.session.active.as_ref().is_some_and(|active| {
                            s.schema
                                .lock()
                                .as_ref()
                                .and_then(|table| table.columns.iter().find(|c| c.name == *field))
                                .is_some_and(|col| {
                                    !import::is_non_importable_column(&active.config.kind, col)
                                })
                        });
                    let format = if editable {
                        let kind = &s.session.active.as_ref()?.config.kind;
                        s.schema
                            .lock()
                            .as_ref()?
                            .columns
                            .iter()
                            .find(|c| c.name == *field)
                            .and_then(|col| {
                                files::Format::detect(
                                    kind,
                                    col,
                                    cell.values.values().get(cell.col)?,
                                )
                            })
                    } else {
                        None
                    };
                    Some((
                        cell.clone(),
                        s.selection_revision,
                        s.hidden_columns.contains(field),
                        editable,
                        s.cell_uses_default(cell),
                        format,
                    ))
                })
                .ok()
                .flatten(),
        };
        let Some((cell, revision, hidden, editable, implicit, format)) = pick else {
            self.last_cell = None;
            self.change_thumbnail(None, window, cx);
            let empty = snapshot
                .as_deref()
                .and_then(|snapshot| self.snapshot_view(snapshot, window, cx))
                .or_else(|| self.structure_view(cx))
                .unwrap_or_else(|| self.outline_view(window, cx));
            return motion::panel_enter(
                "inspector-panel-enter",
                column()
                    .size_full()
                    .bg(paper())
                    .child(dock_title_end())
                    .child(div().flex_1().min_h_0().child(motion::enter_surface(
                        ("inspector-state", 0usize),
                        empty,
                        window,
                        cx,
                    ))),
                px(24.),
                px(0.),
                cx,
            );
        };
        let name = cell.columns[cell.col].clone();
        let value = &cell.values.values()[cell.col];
        if self.last_cell != Some(revision) {
            self.last_cell = Some(revision);
            self.page = 0;
            self.show_raw = false;
            self.collapsed_json.clear();
            self.change_thumbnail(Some(&cell), window, cx);
            let text = if implicit {
                "DEFAULT".into()
            } else if page(value, 0).2 == 1 {
                grid_edit_text(value)
            } else {
                String::new()
            };
            self.edit_input
                .update(cx, |input, cx| input.set_value(text, window, cx));
        }
        let (part, bytes, pages) = page(value, self.page);
        let raw = part.display();
        let weak = cx.weak_entity();
        let missing = matches!(value, DbValue::Null);
        let rich = (!self.show_raw && self.page == 0)
            .then(|| rich_view(value))
            .flatten();
        // Whether the view shows something else than the value as it is stored.
        let mut formatted = rich.is_some() || self.thumbnail.is_some();
        let display = if let Some(note) = value_note(value, implicit) {
            div().italic().text_color(muted()).child(note)
        } else if self.show_raw {
            formatted = true;
            div().child(raw)
        } else if pages == 1
            && let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw)
            && (json.is_object() || json.is_array())
        {
            formatted = true;
            render_json_inspector(
                &json,
                None,
                String::new(),
                0,
                &JsonInspectorView {
                    collapsed: &self.collapsed_json,
                    panel: weak,
                },
                window,
                cx,
            )
        } else if pages > 1 && !matches!(value, DbValue::Bytes(_)) {
            div().child(raw)
        } else {
            let shown = inspector_value(&part, self.page * BYTES_PER_PAGE);
            formatted |= shown != raw;
            div().child(shown)
        };
        let right_owner = self.workspace.clone();
        let input = self.edit_input.clone();
        let owner = self.workspace.clone();
        let enlarge = owner.clone();
        let page_index = self.page;
        let save = owner.clone();
        let load = owner.clone();
        let copy = owner.clone();
        let for_save = cell.clone();
        let for_copy = cell.clone();
        let value_type = if implicit {
            "DEFAULT"
        } else {
            results::value_kind(value)
        };
        let populated = column()
            .size_full()
            .overflow_hidden()
            .bg(paper())
            .child(
                row()
                    .px_3()
                    .h(px(44.))
                    .gap_1()
                    .flex_shrink_0()
                    .when(!locked, |bar| bar.child(self.columns_button()))
                    .when(locked, |bar| {
                        bar.child(glyph(I::Pin, 14.).text_color(accent()))
                    })
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .font_semibold()
                            .text_sm()
                            .child(name.clone()),
                    )
                    .when(
                        !locked
                            && (format.is_some()
                                || matches!(
                                    value,
                                    DbValue::Bytes(_)
                                        | DbValue::Json(_)
                                        | DbValue::Text(_)
                                        | DbValue::DateTime(_)
                                )),
                        |bar| {
                            bar.child(
                                icon_btn("inspector-expand", I::Maximize2, tr("展开查看与编辑"))
                                    .on_click(move |_, w, app| {
                                        let _ = enlarge.update(app, |s, cx| {
                                            s.show_cell_detail(page_index, w, cx)
                                        });
                                    }),
                            )
                        },
                    )
                    .when(!locked, |bar| {
                        bar.child(
                            icon_btn(
                                "inspector-hidden",
                                if hidden { I::Eye } else { I::EyeOff },
                                if hidden {
                                    tr("显示此列")
                                } else {
                                    tr("隐藏此列")
                                },
                            )
                            .on_click(move |_, _, app| {
                                let _ = right_owner.update(app, |s, cx| s.toggle_column(&name, cx));
                            }),
                        )
                    })
                    .child(
                        icon_btn("inspector-save", I::Download, tr("另存完整原值…"))
                            .disabled(implicit)
                            .on_click(move |_, _, app| {
                                let _ = save.update(app, |s, cx| s.save_cell(for_save.clone(), cx));
                            }),
                    )
                    .child(
                        icon_btn("inspector-copy", I::Copy, tr("复制完整原值"))
                            .disabled(implicit)
                            .on_click(move |_, _, app| {
                                let _ = copy.update(app, |s, cx| {
                                    if let Some(value) = for_copy.values.values().get(for_copy.col)
                                    {
                                        cx.write_to_clipboard(value.display().into());
                                        *s.notice.lock() = tr("已复制完整原值").into();
                                        cx.notify();
                                    }
                                });
                            }),
                    ),
            )
            .child(
                row()
                    .gap_1()
                    .px_3()
                    .mb_2()
                    // As high as the button that only some values have.
                    .h(px(23.))
                    .text_xs()
                    .text_color(muted())
                    .child(div().flex_1().truncate().child(if implicit {
                        "DEFAULT".into()
                    } else {
                        if missing {
                            "NULL".into()
                        } else {
                            format!("{value_type}  ·  {} B", count_text(bytes))
                        }
                    }))
                    .when(formatted && !implicit && !missing, |r| {
                        r.child(
                            chip("show-raw")
                                .text_size(px(12.))
                                .text_color(accent())
                                .h(px(23.))
                                .child(if self.show_raw {
                                    tr("格式化")
                                } else {
                                    tr("查看原值")
                                })
                                .on_click(cx.listener(|p, _, _, cx| {
                                    p.show_raw = !p.show_raw;
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(rule())
            .child(
                column().flex_1().overflow_hidden().bg(stripe()).child(
                    column()
                        .w_full()
                        .p_3()
                        .gap_3()
                        .overflow_y_scrollbar()
                        .id(("cell-value", self.page))
                        .when_some(
                            self.thumbnail
                                .as_ref()
                                .map(|v| v.data.clone())
                                .filter(|_| self.page == 0 && !self.show_raw),
                            |r, image| r.child(img(image).max_w(px(245.)).max_h(px(200.))),
                        )
                        .child(rich.unwrap_or_else(|| {
                            div()
                                .w_full()
                                .min_w_0()
                                .whitespace_normal()
                                .flex_shrink_0()
                                .font_family(mono_font())
                                .text_size(px(if matches!(value, DbValue::Bytes(_)) {
                                    10.8
                                } else {
                                    13.
                                }))
                                .line_height(relative(1.6))
                                .child(display)
                        })),
                ),
            )
            .when(pages > 1, |panel| {
                panel.child(rule()).child(
                    row()
                        .p_2()
                        .gap_2()
                        .justify_center()
                        .text_xs()
                        .text_color(muted())
                        .child(
                            icon_btn("inspector-first", I::ChevronsLeft, tr("第一页"))
                                .disabled(self.page == 0)
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.page = 0;
                                    cx.notify();
                                })),
                        )
                        .child(
                            icon_btn("inspector-back", I::ChevronLeft, tr("上一页"))
                                .disabled(self.page == 0)
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.page = s.page.saturating_sub(1);
                                    cx.notify();
                                })),
                        )
                        .child(tf!(
                            "第 {} / {pages} 页",
                            "Page {} / {pages}",
                            self.page + 1
                        ))
                        .child(
                            icon_btn("inspector-next", I::ChevronRight, tr("下一页"))
                                .disabled(self.page + 1 >= pages)
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.page = (s.page + 1).min(pages - 1);
                                    cx.notify();
                                })),
                        )
                        .child(
                            icon_btn("inspector-last", I::ChevronsRight, tr("最后一页"))
                                .disabled(self.page + 1 >= pages)
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.page = pages - 1;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .when_some(format, |panel, format| {
                panel.child(rule()).child(
                    row()
                        .px_2()
                        .py_1()
                        .gap_1()
                        .flex_shrink_0()
                        .child(
                            tool("inspector-upload", I::FileUp, format.label()).on_click(
                                move |_, _, app| {
                                    let _ =
                                        load.update(app, |s, cx| s.choose_cell_file(revision, cx));
                                },
                            ),
                        )
                        .child(div().flex_1())
                        .child(div().text_color(muted()).text_xs().child("16 MiB")),
                )
            })
            .when(editable && pages == 1, |panel| {
                panel.child(rule()).child(
                    column()
                        .p_3()
                        .gap_2()
                        .flex_shrink_0()
                        .child(div().font_medium().text_size(px(13.)).child(tr("编辑值")))
                        .child(
                            Textarea::new(&self.edit_input)
                                .h(px(94.))
                                .aria_label(tr("编辑原始值"))
                                .small(),
                        )
                        .child(
                            row()
                                .gap_1()
                                .child(
                                    div()
                                        .truncate()
                                        .flex_1()
                                        .text_xs()
                                        .text_color(muted())
                                        .child(if matches!(value, DbValue::Bytes(_)) {
                                            tr("十六进制字节")
                                        } else {
                                            tr("NULL 表示空值")
                                        }),
                                )
                                .child(action_btn("stage-value", I::Check, tr("暂存")).on_click(
                                    move |_, _, app| {
                                        let value = input.read(app).value().to_string();
                                        let _ = owner.update(app, |s, cx| {
                                            if !s.grid_query
                                                || s.grid_is_read_only()
                                                || s.selection_revision != revision
                                            {
                                                return;
                                            }
                                            let Some(pick) = s.selected_cell.as_ref() else {
                                                return;
                                            };
                                            s.editing_cell = Some((pick.row, pick.col));
                                            s.keep_current_table();
                                            s.stage_grid_value(&value, cx);
                                            s.editing_cell = None;
                                        });
                                    },
                                )),
                        ),
                )
            });
        motion::panel_enter(
            "inspector-panel-enter",
            column()
                .size_full()
                .bg(paper())
                .child(dock_title_end())
                .child(div().flex_1().min_h_0().child(motion::enter_surface(
                    ("inspector-state", 1usize),
                    populated,
                    window,
                    cx,
                ))),
            px(24.),
            px(0.),
            cx,
        )
    }
}

fn format_inspector_datetime(raw: &str) -> Option<String> {
    if let Ok(value) = chrono::DateTime::parse_from_rfc3339(raw) {
        return Some(value.format("%Y-%m-%d %H:%M:%S%.f %:z").to_string());
    }
    ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"]
        .into_iter()
        .find_map(|format| chrono::NaiveDateTime::parse_from_str(raw, format).ok())
        .map(|value| {
            tf!(
                "{}\n未指定时区",
                "{}\nNo time zone",
                value.format("%Y-%m-%d %H:%M:%S%.f")
            )
        })
}

/// Draws a geometry, a web page or an XML document in a text.
fn rich_view(value: &DbValue) -> Option<Div> {
    let (DbValue::Text(raw) | DbValue::Json(raw)) = value else {
        return None;
    };
    if let Some(scene) = structured::parse_geometry(raw) {
        Some(structured::render_geometry_preview(scene))
    } else if structured::looks_like_html(raw) {
        Some(structured::render_html_preview(
            &structured::extract_html_preview(raw),
        ))
    } else if structured::looks_like_xml(raw) {
        structured::parse_xml_tree(raw)
            .map(|(nodes, truncated)| structured::render_xml_tree(&nodes, truncated))
    } else {
        None
    }
}

/// What to say in place of a value that has no text to show.
fn value_note(value: &DbValue, implicit: bool) -> Option<&'static str> {
    if implicit {
        return Some(tr("写入时使用数据库默认值"));
    }
    match value {
        DbValue::Null => Some(tr("数据库空值")),
        DbValue::Text(text) if text.is_empty() => Some(tr("空内容")),
        DbValue::Bytes(bytes) if bytes.is_empty() => Some(tr("空内容")),
        _ => None,
    }
}

pub(super) fn inspector_value(value: &DbValue, offset: usize) -> String {
    match value {
        DbValue::Json(raw) => serde_json::from_str::<serde_json::Value>(raw)
            .ok()
            .and_then(|v| serde_json::to_string_pretty(&v).ok())
            .unwrap_or_else(|| raw.clone()),
        DbValue::Text(raw) => {
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(raw) {
                serde_json::to_string_pretty(&json).unwrap_or_else(|_| raw.clone())
            } else {
                format_inspector_datetime(raw).unwrap_or_else(|| raw.clone())
            }
        }
        DbValue::Bytes(bytes) => bytes
            .chunks(8)
            .enumerate()
            .map(|(line, chunk)| {
                let hex = chunk
                    .chunks(2)
                    .map(crate::db::value::hex_bytes)
                    .collect::<Vec<_>>()
                    .join(" ");
                let ascii = chunk
                    .iter()
                    .map(|byte| {
                        if (0x20..=0x7e).contains(byte) {
                            *byte as char
                        } else {
                            '.'
                        }
                    })
                    .collect::<String>();
                format!("{:08x}  {:<19}  {}", offset + line * 8, hex, ascii)
            })
            .collect::<Vec<_>>()
            .join("\n"),
        DbValue::DateTime(raw) => format_inspector_datetime(raw).unwrap_or_else(|| raw.clone()),
        _ => value.display(),
    }
}

struct JsonInspectorView<'a> {
    collapsed: &'a BTreeSet<String>,
    panel: WeakEntity<CellInspectorDockPanel>,
}

/// The size of the arrow that folds a part of a JSON value.
const JSON_ARROW: Pixels = px(13.);

/// The text and color of a JSON value that takes one line: any value with nothing inside.
fn json_leaf(value: &serde_json::Value) -> Option<(String, Rgba)> {
    Some(match value {
        serde_json::Value::String(text) => (
            serde_json::to_string(text).unwrap_or_else(|_| format!("\"{text}\"")),
            good(),
        ),
        serde_json::Value::Number(_) => (value.to_string(), warning()),
        serde_json::Value::Bool(_) => (value.to_string(), tone(0x7547a5, 0xc6a0f6)),
        serde_json::Value::Null => ("null".into(), muted()),
        serde_json::Value::Object(map) if map.is_empty() => ("{}".into(), subtext()),
        serde_json::Value::Array(list) if list.is_empty() => ("[]".into(), subtext()),
        serde_json::Value::Object(_) | serde_json::Value::Array(_) => return None,
    })
}

fn render_json_inspector(
    value: &serde_json::Value,
    label: Option<String>,
    path: String,
    depth: usize,
    view: &JsonInspectorView<'_>,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let left = px(4. + depth.min(9) as f32 * 12.);
    // Text starts after the place of the arrow, on lines without an arrow too.
    let text_left = left + JSON_ARROW + px(4.);
    let is_object = value.is_object();
    if let Some((shown, color)) = json_leaf(value) {
        let mut text = label.map_or_else(String::new, |label| format!("{label} "));
        let key = 0..text.len();
        text.push_str(&shown);
        let styles = [
            (key.clone(), HighlightStyle::color(info().into())),
            (key.end..text.len(), HighlightStyle::color(color.into())),
        ];
        return div()
            .min_w_0()
            .pl(text_left)
            .child(StyledText::new(text).with_highlights(styles));
    }

    let open = if is_object { "{" } else { "[" };
    let close = if is_object { "}" } else { "]" };
    let is_collapsed = view.collapsed.contains(&path);
    let chevron = motion::chevron(
        SharedString::from(format!("json-fold-{path}")),
        !is_collapsed,
        f32::from(JSON_ARROW),
        muted(),
        window,
        cx,
    );
    let summary = if is_object {
        tf!(
            "{{ … }}  {} 个键",
            "{{ … }}  {} keys",
            value.as_object().map_or(0, |v| v.len())
        )
    } else {
        tf!(
            "[ … ]  {} 项",
            "[ … ]  {} items",
            value.as_array().map_or(0, |v| v.len())
        )
    };
    let toggle_panel = view.panel.clone();
    let toggle_path = path.clone();
    let mut container = div().flex().flex_col();
    let mut header = div()
        .flex()
        .gap_1()
        .pl(left)
        .cursor_pointer()
        .id(format!("inspector-json-fold-{path}"))
        .map(pressable)
        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
            let path = toggle_path.clone();
            let _ = toggle_panel.update(app, |panel, cx| {
                if !panel.collapsed_json.remove(&path) {
                    panel.collapsed_json.insert(path);
                }
                cx.notify();
            });
        })
        .child(div().pt(px(3.)).child(chevron));
    if let Some(label) = label {
        header = header.child(div().text_color(info()).child(label));
    }
    header = header.child(div().text_color(subtext()).child(if is_collapsed {
        summary
    } else {
        open.into()
    }));
    container = container.child(header);
    if !is_collapsed {
        match value {
            serde_json::Value::Object(map) => {
                for (key, child) in map {
                    // Escape only the JSON pointer. The reader sees the original key.
                    let escaped = key.replace('~', "~0").replace('/', "~1");
                    let child_path = format!("{path}/{escaped}");
                    let label = format!("{}:", serde_json::to_string(key).unwrap_or_default());
                    container = container.child(render_json_inspector(
                        child,
                        Some(label),
                        child_path,
                        depth + 1,
                        view,
                        window,
                        cx,
                    ));
                }
            }
            serde_json::Value::Array(list) => {
                for (index, child) in list.iter().enumerate() {
                    container = container.child(render_json_inspector(
                        child,
                        Some(format!("[{index}]")),
                        format!("{path}/{index}"),
                        depth + 1,
                        view,
                        window,
                        cx,
                    ));
                }
            }
            _ => {}
        }
        container = container.child(div().pl(text_left).text_color(subtext()).child(close));
    }
    container
}

#[cfg(test)]
mod tests {
    use super::{
        BYTES_PER_PAGE, DbValue, TEXT_PER_PAGE, inspector_value, json_leaf, page, value_note,
        write_cell,
    };

    #[test]
    fn test_should_tell_a_missing_value_from_its_text() {
        assert!(value_note(&DbValue::Null, false).is_some());
        assert!(value_note(&DbValue::Text(String::new()), false).is_some());
        assert!(value_note(&DbValue::Text("NULL".into()), false).is_none());
        assert_ne!(
            value_note(&DbValue::Null, false),
            value_note(&DbValue::Null, true)
        );
    }

    #[test]
    fn test_should_fold_only_json_with_something_inside() {
        let text = |json| json_leaf(&json).map(|(text, _)| text);
        assert_eq!(text(serde_json::json!({})).as_deref(), Some("{}"));
        assert_eq!(text(serde_json::json!([])).as_deref(), Some("[]"));
        assert_eq!(text(serde_json::json!("a\n")).as_deref(), Some(r#""a\n""#));
        assert!(text(serde_json::json!({ "a": 1 })).is_none());
        assert!(text(serde_json::json!([null])).is_none());
    }

    #[test]
    fn text_pages_preserve_multibyte_characters_at_boundaries() {
        let raw = "文🔑é".repeat(TEXT_PER_PAGE);
        let value = DbValue::Text(raw.clone());
        let (_, size, pages) = page(&value, 0);
        assert_eq!(size, raw.len());
        let joined = (0..pages)
            .map(|i| page(&value, i).0.display())
            .collect::<String>();
        assert_eq!(joined, raw);
    }

    #[tokio::test]
    async fn binary_preview_pages_keep_offsets_and_save_complete_bytes() {
        let raw = (0..BYTES_PER_PAGE * 2 + 3)
            .map(|i| i as u8)
            .collect::<Vec<_>>();
        let data = DbValue::Bytes(raw.clone());
        let (preview, bytes, pages) = page(&data, 2);
        assert_eq!((bytes, pages), (raw.len(), 3));
        assert_eq!(preview.display(), "000102");
        assert!(inspector_value(&preview, 2 * BYTES_PER_PAGE).starts_with("00000800"));
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("blob.bin");
        write_cell(&path, &data).unwrap();
        assert_eq!(tokio::fs::read(path).await.unwrap(), raw);
    }
}
