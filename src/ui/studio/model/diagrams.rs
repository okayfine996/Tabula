//! Edit named table subsets and annotations without changing the physical
//! schema. Inputs remain in the Studio entity across window changes.
use model::{DiagramNote, DiagramPage, Position, Routing, WIDTH};

use super::*;
use crate::i18n::tr;

const COLORS: [(&str, &str); 4] = [
    ("琥珀", "#FFF2C5"),
    ("薄荷", "#D5F2E5"),
    ("天蓝", "#DBECFF"),
    ("丁香", "#EAE1FF"),
];

#[derive(Clone)]
enum Detail {
    Page,
    Note {
        card: DiagramNote,
        body: Entity<TextareaState>,
    },
}

pub(super) struct Inspector {
    title: Entity<InputState>,
    index: Option<usize>,
    detail: Detail,
    previous: Option<FocusHandle>,
}

impl Model {
    pub(super) fn page(&self) -> Option<&DiagramPage> {
        self.sheet.and_then(|i| self.doc.pages.get(i))
    }

    pub(super) fn visible_tables(&self) -> Vec<usize> {
        let filter = if self.stage == Stage::Diagram {
            self.page()
                .map(|p| p.entities.iter().collect::<BTreeSet<_>>())
        } else {
            None
        };
        self.doc
            .entities
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                filter
                    .as_ref()
                    .is_none_or(|names| names.contains(&e.table.name))
            })
            .map(|(i, _)| i)
            .collect()
    }

    pub(super) fn ensure_visible(&mut self) {
        let tables = self.visible_tables();
        if !tables.contains(&self.current) {
            self.select(tables.first().copied().unwrap_or_default());
        }
    }

    pub(super) fn select_sheet(&mut self, index: Option<usize>) {
        self.sheet = index.filter(|&i| i < self.doc.pages.len());
        self.initial_scale = true;
        self.pan = ScrollHandle::new();
        self.ensure_visible();
    }

    fn free_spot(&self) -> Position {
        let layout = self.doc.diagram(self.page());
        let offset = self.pan.offset();
        let viewport = self.pan.bounds().size;
        let x0 = ((-f32::from(offset.x) / self.zoom).max(0.) / 20.).ceil() * 20. + 20.;
        let y0 = ((-f32::from(offset.y) / self.zoom).max(0.) / 20.).ceil() * 20. + 20.;
        let end_x = x0 + f32::from(viewport.width) / self.zoom - 260.;
        let end_y = y0 + f32::from(viewport.height) / self.zoom - 158.;
        let occupied = layout
            .nodes
            .iter()
            .map(|n| (n.x, n.y, WIDTH, n.height))
            .chain(layout.notes.iter().map(|n| (n.x, n.y, n.width, n.height)))
            .collect::<Vec<_>>();
        for j in 0..25 {
            let y = y0 + j as f32 * 40.;
            if y > end_y {
                break;
            }
            for i in 0..36 {
                let x = x0 + i as f32 * 40.;
                if x > end_x {
                    break;
                }
                if occupied.iter().all(|&(a, b, w, h)| {
                    x + 256. <= a || y + 144. <= b || x >= a + w + 14. || y >= b + h + 14.
                }) {
                    return Position { x, y };
                }
            }
        }
        if layout.width < layout.height {
            Position {
                x: layout.width,
                y: y0,
            }
        } else {
            Position {
                x: x0,
                y: layout.height,
            }
        }
    }
}

impl Studio {
    pub(in crate::ui::studio) fn model_editing(&self) -> bool {
        self.model.inspector.is_some()
    }

    pub(in crate::ui::studio) fn dismiss_model_inspector(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(form) = self.model.inspector.take() else {
            return false;
        };
        self.error = None;
        w.focus(form.previous.as_ref().unwrap_or(&self.focus), cx);
        cx.notify();
        true
    }

    pub(in crate::ui::studio) fn save_design(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || !self.model.initialized || self.model.pending_delete {
            return;
        }
        if self.model_editing() && !self.apply_detail(w, cx) {
            return;
        }
        self.save_model(false, cx);
    }

    fn open_detail(
        &mut self,
        index: Option<usize>,
        detail: Detail,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() || self.model_editing() {
            return;
        }
        let (name, hint) = match &detail {
            Detail::Page => {
                let p = index.and_then(|i| self.model.doc.pages.get(i));
                let selected = p.map_or_else(
                    || {
                        self.model
                            .doc
                            .entities
                            .get(self.model.current)
                            .map(|e| vec![e.table.name.clone()])
                            .unwrap_or_default()
                    },
                    |page| page.entities.clone(),
                );
                self.picker.clear_filter(w, cx);
                self.picker.set(self.model.doc.table_names(), selected, 600);
                (
                    p.map_or("", |page| page.name.as_str()),
                    tr("例如 订单与结算"),
                )
            }
            Detail::Note { card, .. } => (card.title.as_str(), tr("注释标题")),
        };
        let title = text_input(hint, name, w, cx);
        let previous = w.focused(cx);
        title.update(cx, |input, cx| {
            input.focus(w, cx);
            input.select_all(w, cx);
        });
        self.model.inspector = Some(Inspector {
            index,
            title,
            detail,
            previous,
        });
        self.error = None;
        self.message = None;
        cx.notify();
    }

    pub(super) fn edit_note(
        &mut self,
        index: Option<usize>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let m = &self.model;
        let card = if let Some(i) = index {
            let notes = m.page().map_or(&m.doc.notes, |p| &p.notes);
            let Some(note) = notes.get(i) else {
                return;
            };
            note.clone()
        } else {
            let Position { x, y } = m.free_spot();
            DiagramNote {
                title: String::new(),
                body: String::new(),
                x,
                y,
                width: 240.,
                height: 126.,
                color: Some(COLORS[0].1.into()),
            }
        };
        let body = cx.new(|cx| {
            TextareaState::new(w, cx)
                .placeholder(tr("记录字段含义、约束或需要讨论的业务规则…"))
                .default_value(card.body.clone())
        });
        self.open_detail(index, Detail::Note { card, body }, w, cx);
    }

    fn apply_detail(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(form) = &self.model.inspector else {
            return false;
        };
        let title = form.title.read(cx).value().trim().to_owned();
        let index = form.index;
        match form.detail.clone() {
            Detail::Page => {
                let members = self.picker.selection();
                let mut selected = None;
                if !self.revise(
                    |doc| {
                        selected = Some(doc.save_page(index, title, members)?);
                        Ok(())
                    },
                    cx,
                ) {
                    return false;
                }
                self.model.select_sheet(selected);
            }
            Detail::Note { mut card, body } => {
                let sheet = self.model.sheet;
                card.title = title;
                card.body = body.read(cx).value().to_string();
                let (x, y) = (card.x, card.y);
                if !self.revise(|doc| doc.save_note(sheet, index, card), cx) {
                    return false;
                }
                if index.is_none() {
                    let zoom = self.model.zoom;
                    self.model.pan.set_offset(point(
                        px(-(x * zoom - 54.).max(0.)),
                        px(-(y * zoom - 54.).max(0.)),
                    ));
                }
            }
        }
        self.dismiss_model_inspector(w, cx);
        true
    }

    fn remove_detail(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.model.inspector else {
            return;
        };
        let Some(index) = form.index else {
            return;
        };
        let sheet = self.model.sheet;
        let is_page = matches!(form.detail, Detail::Page);
        if self.revise(
            |doc| {
                if is_page {
                    doc.remove_page(index)
                } else {
                    doc.remove_note(sheet, index)
                }
            },
            cx,
        ) {
            if is_page {
                self.model.select_sheet(None);
            }
            self.dismiss_model_inspector(w, cx);
        }
    }
}

impl Studio {
    fn note_form(
        &self,
        card: &DiagramNote,
        body: &Entity<TextareaState>,
        cx: &Context<Self>,
    ) -> Div {
        let mut palette = row().gap_2();
        for (name, hex) in COLORS {
            let name = tr(name);
            let selected =
                card.color.as_deref() == Some(hex) || card.color.is_none() && hex == "#FFF2C5";
            let tint = parse_hex_color(hex).unwrap_or_else(paper);
            palette = palette.child(
                Button::new(SharedString::from(format!("model-note-color-{name}")))
                    .ghost()
                    .small()
                    .selected(selected)
                    .toggled(selected)
                    .accessibility_label(name)
                    .child(
                        row()
                            .gap_2()
                            .child(
                                div()
                                    .size_4()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(line())
                                    .bg(tint),
                            )
                            .child(name),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if let Some(Inspector {
                            detail: Detail::Note { card, .. },
                            ..
                        }) = &mut s.model.inspector
                        {
                            card.color = Some(hex.into());
                            cx.notify();
                        }
                    })),
            );
        }
        scroll_body(
            column()
                .gap_3()
                .p_4()
                .child(heading(I::Pencil, tr("正文")))
                .child(prose_area(
                    Textarea::new(body)
                        .small()
                        .h(rems(8.))
                        .aria_label(tr("图页注释正文")),
                ))
                .child(caption(tr(
                    "最多 2,000 个字。双击画布上的注释可查看和编辑完整内容。"
                )))
                .child(heading(I::Layers, tr("便签颜色")))
                .child(palette),
        )
    }

    pub(super) fn diagram_inspector(&self, form: &Inspector, cx: &Context<Self>) -> Div {
        let edit = form.index.is_some();
        let page = matches!(form.detail, Detail::Page);
        let (icon, name) = match (page, edit) {
            (true, true) => (I::Layers, tr("编辑图页")),
            (true, false) => (I::Layers, tr("新建图页")),
            (false, true) => (I::Pencil, tr("编辑注释")),
            (false, false) => (I::Pencil, tr("新建注释")),
        };
        let valid =
            !form.title.read(cx).value().trim().is_empty() && (!page || !self.picker.empty());
        let content = match &form.detail {
            Detail::Page => self.table_picker(cx),
            Detail::Note { card, body } => self.note_form(card, body, cx),
        };
        column()
            .size_full()
            .child(
                toolbar()
                    .child(heading(icon, name))
                    .child(separator())
                    .child(input(
                        &form.title,
                        if page {
                            tr("图页名称")
                        } else {
                            tr("注释标题")
                        },
                        0.,
                    )),
            )
            .child(content)
            .child(
                footer()
                    .when(edit, |r| {
                        r.child(
                            tool(
                                "diagram-delete",
                                I::Trash,
                                if page {
                                    tr("删除图页")
                                } else {
                                    tr("删除注释")
                                },
                            )
                            .tooltip(tr("仅从当前模型移除，可撤销"))
                            .text_color(danger())
                            .on_click(cx.listener(|s, _, w, cx| s.remove_detail(w, cx))),
                        )
                    })
                    .child(
                        caption(if page {
                            tr("各图页共用表结构，位置与注释独立。")
                        } else {
                            tr("注释只保存在本图页。")
                        })
                        .flex_1()
                        .truncate(),
                    )
                    .child(
                        tool("diagram-cancel", I::X, tr("取消")).on_click(cx.listener(
                            |s, _, w, cx| {
                                s.dismiss_model_inspector(w, cx);
                            },
                        )),
                    )
                    .child(
                        action_btn(
                            "diagram-apply",
                            I::Check,
                            if edit { tr("应用") } else { tr("添加") },
                        )
                        .disabled(!valid)
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.apply_detail(w, cx);
                        })),
                    ),
            )
    }

    pub(super) fn diagram_bar(&self, compact: bool, info: String, cx: &Context<Self>) -> Div {
        let m = &self.model;
        let pages = std::iter::once(tr("模型总览").to_owned())
            .chain(m.doc.pages.iter().map(|p| p.name.clone()))
            .collect();
        let current = m
            .page()
            .map_or(tr("模型总览"), |p| p.name.as_str())
            .to_owned();
        let ortho = m.doc.routing == Routing::Orthogonal;
        row()
            .h(rems(2.65))
            .gap_1()
            .px_2()
            .flex_shrink_0()
            .border_t_1()
            .border_color(line())
            .child(choice(
                "diagram-pages",
                if compact { 156. } else { 181. },
                current,
                pages,
                cx,
                |s, i, _, _| s.model.select_sheet(i.checked_sub(1)),
            ))
            .child(
                icon_btn("diagram-new", I::Plus, tr("新建图页…"))
                    .disabled(m.doc.entities.is_empty())
                    .on_click(cx.listener(|s, _, w, cx| s.open_detail(None, Detail::Page, w, cx))),
            )
            .when(m.sheet.is_some(), |r| {
                r.child(
                    icon_btn("diagram-rename", I::Pencil, tr("编辑图页和选表…")).on_click(
                        cx.listener(|s, _, w, cx| {
                            s.open_detail(s.model.sheet, Detail::Page, w, cx)
                        }),
                    ),
                )
            })
            .child(separator())
            .child(caption(info).map(|text| {
                // In a narrow pane, the buttons at the end stay in view.
                if self.half_width() {
                    text.min_w_0().truncate()
                } else {
                    text.flex_shrink_0()
                }
            }))
            .child(div().flex_1())
            .when(
                !compact && !m.dirty && m.doc.level != Level::Conceptual,
                |r| {
                    r.child(
                        caption(tr("拖动字段到目标键以建立关系"))
                            .min_w_0()
                            .truncate(),
                    )
                },
            )
            .when(!compact && m.dirty, |r| r.child(caption(tr("会话草稿"))))
            .child(
                icon_btn("diagram-route", I::Workflow, tr("直角连线"))
                    .selected(ortho)
                    .toggled(ortho)
                    .when(ortho, |b| b.bg(selected()).text_color(accent()))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.revise(
                            |d| {
                                d.routing = if ortho {
                                    Routing::Curved
                                } else {
                                    Routing::Orthogonal
                                };
                                Ok(())
                            },
                            cx,
                        );
                    })),
            )
            .child(
                icon_btn("diagram-map", I::ScanLine, tr("显示导航缩略图"))
                    .selected(m.overview)
                    .toggled(m.overview)
                    .when(m.overview, |b| b.bg(selected()).text_color(accent()))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.model.overview = !s.model.overview;
                        cx.notify();
                    })),
            )
    }
}
