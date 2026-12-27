//! Drag operations are scoped to a single model view and page.
use std::{cell::Cell, f32::consts::TAU, mem};

use model::{DiagramItem, DiagramNote, Drawing, HEADER, Position, ROW, Routing, WIDTH, first_half};

use super::*;
use crate::i18n::{tf, tr};

#[derive(Clone)]
struct DragItem {
    owner: EntityId,
    sheet: Option<usize>,
    item: DiagramItem,
    offset: Rc<Cell<(f32, f32)>>,
    began: Rc<Cell<bool>>,
}
impl Model {
    pub(super) fn center_selected(&self) {
        if let Some(e) = self.doc.entities.get(self.current) {
            let position = self
                .page()
                .and_then(|page| page.positions.get(&e.table.name));
            let here = position.copied().unwrap_or(Position { x: e.x, y: e.y });
            let view = self.pan.bounds().size;
            let x = ((here.x + WIDTH * 0.5) * self.zoom - f32::from(view.width) * 0.5).max(0.);
            let y = (here.y * self.zoom - 24.).max(0.);
            self.pan.set_offset(point(px(-x), px(-y)));
        }
    }
}

fn edges(d: &mut Drawing, selected: usize, zoom: f32) -> impl IntoElement {
    let edges = mem::take(&mut d.edges);
    let notation = d.notation;
    let routing = d.routing;
    canvas(
        |_, _, _| (),
        move |bounds, _, w, _| {
            let p = |x: f32, y: f32| bounds.origin + point(px(x * zoom), px(y * zoom));
            for edge in edges {
                let [(x, y), (a, _), (b, _), (u, v)] = edge.points;
                let active = edge.from == selected || edge.to == selected;
                let stroke = if active {
                    accent()
                } else {
                    tone(0x9bafb9, 0x4c6171)
                };
                let sign_child = if a > x { 1. } else { -1. };
                let sign_parent = if b > u { 1. } else { -1. };
                let mut path = PathBuilder::stroke(px(if active { 1.8 } else { 1.3 }));
                let whole = |path: &mut PathBuilder| {
                    path.move_to(p(x, y));
                    if routing == Routing::Orthogonal {
                        path.line_to(p(a, y));
                        path.line_to(p(a, v));
                        path.line_to(p(u, v));
                    } else {
                        path.cubic_bezier_to(p(u, v), p(a, y), p(b, v));
                    }
                };
                if notation == Notation::Barker {
                    let mut dashed = PathBuilder::stroke(px(if active { 1.8 } else { 1.3 }))
                        .dash_array(&[px(5.), px(4.)]);
                    whole(&mut dashed);
                    if let Ok(dashed) = dashed.build() {
                        w.paint_path(dashed, stroke);
                    }
                } else {
                    whole(&mut path);
                }
                match notation {
                    Notation::CrowsFoot => {
                        let cx = x + sign_child * 12.;
                        path.move_to(p(cx, y));
                        path.line_to(p(x, y - 5.));
                        path.move_to(p(cx, y));
                        path.line_to(p(x, y));
                        path.move_to(p(cx, y));
                        path.line_to(p(x, y + 5.));
                        if edge.nullable {
                            let ox = x + sign_child * 18.;
                            path.move_to(p(ox + 3.5, y));
                            for step in 1..=16 {
                                let angle = step as f32 * TAU / 16.;
                                path.line_to(p(ox + 3.5 * angle.cos(), y + 3.5 * angle.sin()));
                            }
                        } else {
                            let bx = x + sign_child * 16.;
                            path.move_to(p(bx, y - 5.));
                            path.line_to(p(bx, y + 5.));
                        }
                        let b1 = u + sign_parent * 6.;
                        let b2 = u + sign_parent * 11.;
                        path.move_to(p(b1, v - 5.));
                        path.line_to(p(b1, v + 5.));
                        path.move_to(p(b2, v - 5.));
                        path.line_to(p(b2, v + 5.));
                    }
                    Notation::Idef1x => {
                        let dx = x + sign_child * 5.;
                        path.move_to(p(dx - 3., y));
                        path.line_to(p(dx, y - 3.));
                        path.line_to(p(dx + 3., y));
                        path.line_to(p(dx, y + 3.));
                        path.line_to(p(dx - 3., y));
                    }
                    Notation::Barker => {
                        let fan = x + sign_child * 12.;
                        for end in [y - 5., y, y + 5.] {
                            path.move_to(p(fan, y));
                            path.line_to(p(x, end));
                        }
                        // The child's half is solid when it needs a parent.
                        if !edge.nullable {
                            path.move_to(p(x, y));
                            if routing == Routing::Orthogonal {
                                path.line_to(p(a, y));
                                path.line_to(p(a, f32::midpoint(y, v)));
                            } else {
                                let [c, d, end] = first_half([(x, y), (a, y), (b, v), (u, v)]);
                                path.cubic_bezier_to(p(end.0, end.1), p(c.0, c.1), p(d.0, d.1));
                            }
                        }
                        if edge.identifying {
                            let bar = x + sign_child * 16.;
                            path.move_to(p(bar, y - 5.));
                            path.line_to(p(bar, y + 5.));
                        }
                    }
                    Notation::Uml | Notation::Simple => {
                        path.move_to(p(u + 7. * sign_parent, v - 4.));
                        path.line_to(p(u, v));
                        path.line_to(p(u + 7. * sign_parent, v + 4.));
                    }
                }
                if let Ok(path) = path.build() {
                    w.paint_path(path, stroke);
                }
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

impl Studio {
    fn move_diagram_item(&mut self, event: &DragMoveEvent<DragItem>, cx: &mut Context<Self>) {
        let m = &mut self.model;
        if self.busy.is_some() || m.stage != Stage::Diagram {
            return;
        }
        let drag = event.drag(cx);
        if drag.owner != cx.entity_id() || drag.sheet != m.sheet || m.inspector.is_some() {
            return;
        }
        if !drag.began.replace(true) {
            m.remember();
            if let DiagramItem::Table(i) = drag.item {
                m.select(i);
            }
        }
        let origin = event.bounds.origin;
        let pos = event.event.position;
        let (x, y) = drag.offset.get();
        let snap = |delta: f32| ((delta / m.zoom / 4.).round() * 4.).clamp(8., 40000.);
        let next = Position {
            x: snap(f32::from(pos.x - origin.x) - x),
            y: snap(f32::from(pos.y - origin.y) - y),
        };
        if let Err(error) = m.doc.move_item(m.sheet, drag.item, next) {
            self.error = Some(error.to_string());
        }
        cx.notify()
    }
    pub(super) fn create_entity(&mut self, cx: &mut Context<Self>) {
        let n = self.model.doc.entities.len();
        let mut count = n.saturating_add(1);
        let name = loop {
            let name = format!("table_{count}");
            if !self.model.doc.entities.iter().any(|e| e.table.name == name) {
                break name;
            }
            count = count.saturating_add(1);
        };
        let sheet = self.model.sheet;
        if self.revise(
            |doc| {
                doc.create(name.clone())?;
                if let Some(i) = sheet {
                    let page = doc.pages.get(i).context(tr("图页不存在"))?;
                    let mut items = page.entities.clone();
                    items.push(name);
                    doc.save_page(Some(i), page.name.clone(), items)?;
                }
                Ok(())
            },
            cx,
        ) {
            self.model.select(n);
            self.model_stage(Stage::Fields, cx)
        }
    }
    pub(super) fn model_diagram(&mut self, compact: bool, w: &Window, cx: &Context<Self>) -> Div {
        let mut layout = self.model.doc.diagram(self.model.page());
        let info = if self.model.sheet.is_none() {
            self.model.doc.info()
        } else {
            tf!(
                "{} 张表 · {} 个关系 · {} 条注释",
                "Tables: {} · Relationships: {} · Notes: {}",
                layout.nodes.len(),
                layout.edges.len(),
                layout.notes.len()
            )
        };
        let mut out = column().flex_1().min_h_0().size_full();
        let (width, height) = self.frame_size(w);
        let padding = if self.place == host::Place::Tab {
            0.
        } else if compact {
            150.
        } else {
            171.
        };
        let fit = (((width - padding).max(500.) - 66.) / layout.width)
            .min(((height - 268.).max(86.)) / layout.height)
            .clamp(0.15, 1.25);
        if self.model.initial_scale {
            self.model.initial_scale = false;
            self.model.zoom = fit.clamp(0.68, 1.0);
        }
        let m = &self.model;
        let z = m.zoom;
        out = out.child(self.diagram_header(compact, fit, cx));
        if layout.nodes.is_empty() && layout.notes.is_empty() && m.sheet.is_some() {
            return out
                .child(blank(
                    I::Layers,
                    tr("图页未选择表"),
                    tr("编辑图页可以重新选择需要显示的表。"),
                ))
                .child(self.diagram_bar(compact, info, cx));
        }
        if layout.nodes.is_empty() && layout.notes.is_empty() {
            return out.child(
                column()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(glyph(I::Network, 28.).text_color(soft_icon()))
                    .child(div().font_semibold().child(tr("开始设计模型")))
                    .child(caption(tr("先添加数据表，或读取当前连接的表结构。")))
                    .child(
                        row()
                            .gap_2()
                            .child(
                                tool("pull-model", I::Database, tr("从数据库生成")).on_click(
                                    cx.listener(|s, _, _, cx| {
                                        s.model_action(Action::Reverse, 0, cx)
                                    }),
                                ),
                            )
                            .child(
                                tool("subset-model", I::ListChecks, tr("选表生成")).on_click(
                                    cx.listener(|s, _, _, cx| {
                                        s.model_action(Action::Subset, 0, cx)
                                    }),
                                ),
                            )
                            .child(tool("import-model", I::FileUp, tr("从文件导入")).on_click(
                                cx.listener(|s, _, _, cx| s.model_action(Action::Import, 0, cx)),
                            )),
                    ),
            );
        }
        let show_grid = m.show_grid;
        let surface_w = layout.width * z + 48.;
        let surface_h = layout.height * z + 48.;
        let navigator = m.overview.then(|| self.navigator(&layout, cx));
        let notes = mem::take(&mut layout.notes);
        let mut surface = div()
            .relative()
            .id("diagram-surface")
            .flex_shrink_0()
            .w(px(surface_w))
            .min_w_full()
            .h(px(surface_h))
            .min_h_full()
            .when(show_grid, |s| {
                let step = (20. * z).max(12.);
                s.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, w, _| {
                            let dot_color = tone(0xcfd9e0, 0x333e4a);
                            let clip = w.content_mask().bounds;
                            let indexes = |start: Pixels, extent: Pixels| {
                                let first = ((f32::from(start) / step).floor() as usize).max(1);
                                let count = ((f32::from(extent) / step).ceil() as usize).min(200);
                                first..first.saturating_add(count).saturating_add(2)
                            };
                            let rows = indexes(clip.top() - bounds.top(), clip.size.height);
                            let cols = indexes(clip.left() - bounds.left(), clip.size.width);
                            for r in rows {
                                for c in cols.clone() {
                                    let origin = bounds.origin
                                        + point(px(c as f32 * step), px(r as f32 * step));
                                    w.paint_quad(fill(
                                        Bounds::new(origin, size(px(2.), px(2.))),
                                        dot_color,
                                    ));
                                }
                            }
                        },
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                )
            })
            .child(edges(&mut layout, m.current, z))
            .on_drag_move(
                cx.listener(|s, e: &DragMoveEvent<DragItem>, _, cx| s.move_diagram_item(e, cx)),
            );
        for node in layout.nodes {
            surface = surface.child(self.table_card(node, cx));
        }
        for (i, note) in notes.into_iter().enumerate() {
            surface = surface.child(self.note_card(i, note, cx));
        }
        out.child(
            div()
                .flex_1()
                .min_h_0()
                .relative()
                .bg(panel())
                .overflow_hidden()
                .child(
                    div()
                        .id("model-viewport")
                        .size_full()
                        .overflow_scroll()
                        .track_scroll(&m.pan)
                        .child(surface),
                )
                .vertical_scrollbar(&m.pan)
                .horizontal_scrollbar(&m.pan)
                .when_some(navigator, |view, map| view.child(map)),
        )
        .child(self.diagram_bar(compact, info, cx))
    }
}

impl Studio {
    fn diagram_header(&self, compact: bool, fit: f32, cx: &Context<Self>) -> Div {
        let m = &self.model;
        let z = m.zoom;
        let header = wrapping_toolbar()
            .gap_1()
            .px_2()
            .child(self.model_table_choice(if compact { by_locale(126., 112.) } else { 160. }, cx))
            .child(choice(
                "diagram-level",
                by_locale(92., 110.),
                m.doc.level.label(),
                names(&Level::ALL, Level::label),
                cx,
                |s, i, _, cx| {
                    let _ = s.revise(
                        |d| {
                            d.level = *Level::ALL.get(i).context(tr("未知模型层级"))?;
                            Ok(())
                        },
                        cx,
                    );
                },
            ))
            .child(choice(
                "diagram-notation",
                114.,
                m.doc.notation.label(),
                names(&Notation::ALL, Notation::label),
                cx,
                |s, i, _, cx| {
                    let _ = s.revise(
                        |d| {
                            d.notation = *Notation::ALL.get(i).context(tr("未知关系标记"))?;
                            Ok(())
                        },
                        cx,
                    );
                },
            ))
            .when(m.doc.level != Level::Physical, |bar| {
                bar.child(
                    icon_btn("promote-model", I::ArrowUp, tr("提升模型层级")).on_click(
                        cx.listener(|s, _, _, cx| {
                            let next = if s.model.doc.level == Level::Conceptual {
                                Level::Logical
                            } else {
                                Level::Physical
                            };
                            let _ = s.revise(
                                |d| {
                                    d.promote_level(next);
                                    Ok(())
                                },
                                cx,
                            );
                        }),
                    ),
                )
            })
            .child(
                (if compact {
                    icon_btn("new-entity", I::Plus, tr("添加表"))
                } else {
                    tool("new-entity", I::Plus, tr("新表"))
                })
                .on_click(cx.listener(|s, _, _, cx| s.create_entity(cx))),
            )
            .child(
                (if compact {
                    icon_btn("add-diagram-note", I::FileCode, tr("新建注释…"))
                } else {
                    tool("add-diagram-note", I::FileCode, tr("注释…"))
                })
                .on_click(cx.listener(|s, _, w, cx| s.edit_note(None, w, cx))),
            )
            .child(
                (if compact {
                    icon_btn(
                        "edit-entity",
                        I::Pencil,
                        by_locale(tr("编辑字段"), "Edit column"),
                    )
                } else {
                    tool("edit-entity", I::Pencil, tr("编辑"))
                })
                .disabled(m.doc.entities.is_empty())
                .on_click(cx.listener(|s, _, _, cx| s.model_stage(Stage::Fields, cx))),
            )
            .child(div().flex_1());
        // One group, so that it moves to the next line together.
        let view = row()
            .gap_1()
            .child(
                Button::new("toggle-model-grid")
                    .ghost()
                    .small()
                    .label(tr("网格"))
                    .toggled(m.show_grid)
                    .selected(m.show_grid)
                    .when(m.show_grid, |c| c.bg(selected()).text_color(accent()))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.model.show_grid = !s.model.show_grid;
                        cx.notify();
                    })),
            )
            .child(
                icon_btn("align-model-grid", I::Layers, tr("对齐到网格")).on_click(cx.listener(
                    |s, _, _, cx| {
                        let sheet = s.model.sheet;
                        s.revise(|d| d.align_to_grid(sheet, 20.), cx);
                    },
                )),
            )
            .child(
                icon_btn("autolayout", I::LayoutGrid, tr("按关系自动布局")).on_click(cx.listener(
                    |s, _, _, cx| {
                        let sheet = s.model.sheet;
                        s.revise(|d| d.arrange(sheet), cx);
                        s.model.initial_scale = true;
                        s.model.pan.set_offset(point(px(0.), px(0.)));
                    },
                )),
            );
        let zooms = [0.5, 0.68, 0.86, 1., 1.15, 1.35, 1.6];
        header.child(
            view.child(choice(
                "zoom-model",
                80.,
                format!("{:.0}%", z * 100.),
                std::iter::once(tr("适应画布").to_string())
                    .chain(zooms.iter().map(|z| format!("{:.0}%", z * 100.)))
                    .collect(),
                cx,
                move |s, n, _, _| {
                    s.model.zoom = n
                        .checked_sub(1)
                        .and_then(|i| zooms.get(i).copied())
                        .unwrap_or(fit);
                    if n == 0 {
                        s.model.pan.set_offset(point(px(0.), px(0.)))
                    } else {
                        s.model.center_selected()
                    }
                },
            )),
        )
    }

    fn table_card(&self, node: model::Node, cx: &Context<Self>) -> Stateful<Div> {
        let m = &self.model;
        let z = m.zoom;

        let i = node.id;
        let active = m.current == i;
        let tint = node.color.as_deref().and_then(parse_hex_color);
        let drag = DragItem {
            item: DiagramItem::Table(i),
            owner: cx.entity_id(),
            sheet: m.sheet,
            offset: Rc::default(),
            began: Rc::default(),
        };
        let mut box_ = column()
            .id(("model-node", i))
            .absolute()
            .left(px(node.x * z))
            .top(px(node.y * z))
            .w(px(WIDTH * z))
            .h(px(node.height * z))
            .border_1()
            .border_color(if active {
                accent()
            } else {
                tint.unwrap_or_else(line)
            })
            .rounded(px(7. * z))
            .bg(paper())
            .overflow_hidden()
            .on_click(cx.listener(move |s, event: &ClickEvent, _, cx| {
                if s.busy.is_some() {
                    return;
                }
                s.model.select(i);
                if event.click_count() >= 2 {
                    s.model_stage(Stage::Fields, cx)
                }
                cx.notify()
            }))
            .child(
                row()
                    .id(("node-title", i))
                    .cursor_grab()
                    .h(px(HEADER * z))
                    .px(px(10. * z))
                    .gap(px(6. * z))
                    .flex_shrink_0()
                    .when_some(tint, |r, c| r.border_l_4().border_color(c))
                    .bg(if active {
                        selected()
                    } else {
                        tone(0xeaf0f4, 0x262f39)
                    })
                    .text_color(if active { accent() } else { ink() })
                    .child(glyph(I::Table2, 14. * z))
                    .child(cell(0., node.title).font_semibold().text_size(px(13. * z)))
                    .child(div().text_size(px(11. * z)).child(node.tag))
                    .on_drag(drag, |d, of, _, cx| {
                        d.offset.set((f32::from(of.x), f32::from(of.y)));
                        cx.new(|_| Empty)
                    }),
            );
        for line in node.rows {
            let field = row()
                .w_full()
                .h(px(ROW * z))
                .gap(px(4. * z))
                .px(px(8. * z))
                .flex_shrink_0()
                .text_size(px(12.5 * z))
                .child(
                    cell(20. * z, line.key)
                        .font_medium()
                        .text_size(px(10. * z))
                        .text_color(if line.key == "PK" {
                            tone(0xa76a1e, 0xe3b879)
                        } else {
                            accent()
                        }),
                )
                .child(cell(0., line.name))
                .child(
                    div()
                        .max_w(px(94. * z))
                        .text_size(px(11.5 * z))
                        .truncate()
                        .text_color(muted())
                        .child(line.label),
                );
            box_ = box_.child(self.diagram_field(field, i, line.column, cx));
        }
        box_
    }

    fn note_card(&self, i: usize, note: DiagramNote, cx: &Context<Self>) -> Stateful<Div> {
        let z = self.model.zoom;
        let (fill, border) = match note.color.as_deref() {
            Some("#D5F2E5") => (tone(0xd5f2e5, 0x1d3b32), tone(0x8fcbb1, 0x416f5d)),
            Some("#DBECFF") => (tone(0xdbecff, 0x20364c), tone(0x9fc6ea, 0x436686)),
            Some("#EAE1FF") => (tone(0xeae1ff, 0x342c48), tone(0xc0b1e6, 0x625380)),
            _ => (tone(0xfff2c5, 0x3b321d), tone(0xd6c48a, 0x76623b)),
        };
        let drag = DragItem {
            item: DiagramItem::Note(i),
            owner: cx.entity_id(),
            sheet: self.model.sheet,
            offset: Rc::default(),
            began: Rc::default(),
        };
        column()
            .id(("diagram-note", i))
            .absolute()
            .left(px(note.x * z))
            .top(px(note.y * z))
            .w(px(note.width * z))
            .h(px(note.height * z))
            .rounded(px(6. * z))
            .overflow_hidden()
            .border_1()
            .border_color(border)
            .bg(fill)
            .text_color(ink())
            .on_click(cx.listener(move |s, event: &ClickEvent, w, cx| {
                cx.stop_propagation();
                if event.click_count() >= 2 {
                    s.edit_note(Some(i), w, cx);
                }
            }))
            .child(
                row()
                    .id(("diagram-note-title", i))
                    .cursor_grab()
                    .flex_shrink_0()
                    .gap_1()
                    .h(px((32. * z).max(24.)))
                    .pl(px(10. * z))
                    .pr_1()
                    .child(cell(0., note.title).font_semibold().text_size(px(13. * z)))
                    .child(
                        icon_btn(
                            SharedString::from(format!("diagram-note-edit-{i}")),
                            I::Pencil,
                            tr("编辑注释…"),
                        )
                        .on_click(cx.listener(move |s, _, w, cx| s.edit_note(Some(i), w, cx))),
                    )
                    .on_drag(drag, |d, offset, _, cx| {
                        d.offset.set((f32::from(offset.x), f32::from(offset.y)));
                        cx.new(|_| Empty)
                    }),
            )
            .child(
                div()
                    .px(px(10. * z))
                    .py(px(3. * z))
                    .text_size(px(12. * z))
                    .line_height(px(17. * z))
                    .overflow_hidden()
                    .child(note.body),
            )
    }

    fn navigator(&self, layout: &Drawing, cx: &Context<Self>) -> Stateful<Div> {
        let scale = (164. / layout.width).min(106. / layout.height);
        let width = layout.width * scale;
        let height = layout.height * scale;
        let rects = layout
            .nodes
            .iter()
            .map(|n| {
                (
                    n.x,
                    n.y,
                    WIDTH,
                    n.height,
                    if self.model.current == n.id {
                        accent()
                    } else {
                        soft_icon()
                    },
                )
            })
            .chain(
                layout
                    .notes
                    .iter()
                    .map(|n| (n.x, n.y, n.width, n.height, warning())),
            )
            .collect::<Vec<_>>();
        let pan = self.model.pan.clone();
        let zoom = self.model.zoom;
        let hit = Rc::new(Cell::new(Bounds::<Pixels>::default()));
        let target = hit.clone();
        let mini = canvas(
            |_, _, _| (),
            move |bounds, _, w, _| {
                hit.set(bounds);
                let at = |x: f32, y: f32| bounds.origin + point(px(x * scale), px(y * scale));
                for (x, y, width, height, color) in rects {
                    let dim = size(px((width * scale).max(1.)), px((height * scale).max(1.)));
                    w.paint_quad(fill(Bounds::new(at(x, y), dim), color));
                }
                let off = pan.offset();
                let viewport = pan.bounds().size;
                let x = -f32::from(off.x) / zoom;
                let y = -f32::from(off.y) / zoom;
                let max_x = (x + f32::from(viewport.width) / zoom).min(width / scale);
                let max_y = (y + f32::from(viewport.height) / zoom).min(height / scale);
                let mut path = PathBuilder::stroke(px(1.6));
                path.move_to(at(x, y));
                path.line_to(at(max_x, y));
                path.line_to(at(max_x, max_y));
                path.line_to(at(x, max_y));
                path.line_to(at(x, y));
                if let Ok(path) = path.build() {
                    w.paint_path(path, accent());
                }
            },
        )
        .w(px(width))
        .h(px(height));
        div()
            .id("model-map")
            .absolute()
            .right_4()
            .bottom_4()
            .occlude()
            .rounded_md()
            .border_1()
            .border_color(line())
            .bg(paper())
            .p_2()
            .child(mini)
            .on_click(cx.listener(move |s, event: &ClickEvent, _, cx| {
                let rect = target.get();
                if !rect.contains(&event.position()) {
                    return;
                }
                cx.stop_propagation();
                let delta = event.position() - rect.origin;
                let viewport = s.model.pan.bounds().size;
                let top = |d: Pixels, v: Pixels| {
                    px(-(f32::from(d) * zoom / scale - f32::from(v) / 2.).max(0.))
                };
                s.model.pan.set_offset(point(
                    top(delta.x, viewport.width),
                    top(delta.y, viewport.height),
                ));
                cx.notify();
            }))
    }
}
