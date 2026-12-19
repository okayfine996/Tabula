use model::{Drawing, HEADER, ROW, WIDTH};

use super::*;

#[derive(Clone)]
struct DragEntity {
    index: usize,
    offset: Rc<std::cell::Cell<(f32, f32)>>,
    began: Rc<std::cell::Cell<bool>>,
}
impl Model {
    pub(super) fn center_selected(&self) {
        if let Some(e) = self.doc.entities.get(self.current) {
            let view = self.pan.bounds().size;
            let x = ((e.x + WIDTH * 0.5) * self.zoom - f32::from(view.width) * 0.5).max(0.);
            let y = (e.y * self.zoom - 24.).max(0.);
            self.pan.set_offset(point(px(-x), px(-y)));
        }
    }
}

fn edges(d: &mut Drawing, selected: usize, zoom: f32) -> impl IntoElement {
    let edges = std::mem::take(&mut d.edges);
    gpui_kit::canvas(
        |_, _, _| (),
        move |bounds, _, w, _| {
            let p = |x: f32, y: f32| bounds.origin + point(px(x * zoom), px(y * zoom));
            for edge in edges {
                let [(x, y), (a, _), (b, _), (u, v)] = edge.points;
                let active = edge.from == selected || edge.to == selected;
                let side = if b > u { 1. } else { -1. };
                let mut path = PathBuilder::stroke(px(if active { 1.8 } else { 1.3 }));
                path.move_to(p(x, y));
                path.cubic_bezier_to(p(u, v), p(a, y), p(b, v));
                path.move_to(p(u + 7. * side, v - 4.));
                path.line_to(p(u, v));
                path.line_to(p(u + 7. * side, v + 4.));
                if let Ok(path) = path.build() {
                    w.paint_path(
                        path,
                        if active {
                            accent()
                        } else {
                            tone(0x9bafb9, 0x4c6171)
                        },
                    );
                }
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

impl Studio {
    fn move_entity(&mut self, event: &DragMoveEvent<DragEntity>, cx: &mut Context<Self>) {
        let m = &mut self.model;
        if self.busy.is_some() || m.stage != Stage::Diagram {
            return;
        }
        let drag = event.drag(cx);
        let i = drag.index;
        if i >= m.doc.entities.len() {
            return;
        }
        if !drag.began.replace(true) {
            m.remember();
            m.select(i);
        }
        let origin = event.bounds.origin;
        let pos = event.event.position;
        let (x, y) = drag.offset.get();
        let snap = |delta: f32| ((delta / m.zoom / 4.).round() * 4.).clamp(8., 40000.);
        let e = &mut m.doc.entities[i];
        e.x = snap(f32::from(pos.x - origin.x) - x);
        e.y = snap(f32::from(pos.y - origin.y) - y);
        cx.notify()
    }
    pub(super) fn create_entity(&mut self, cx: &mut Context<Self>) {
        let n = self.model.doc.entities.len();
        let mut count = n + 1;
        let name = loop {
            let name = format!("table_{count}");
            if !self.model.doc.entities.iter().any(|e| e.table.name == name) {
                break name;
            }
            count += 1;
        };
        if self.revise(|doc| doc.create(name).map(|_| ()), cx) {
            self.model.select(n);
            self.model_stage(Stage::Fields, cx)
        }
    }
    pub(super) fn model_diagram(&mut self, compact: bool, w: &Window, cx: &Context<Self>) -> Div {
        let mut layout = self.model.doc.drawing();
        let mut out = column().flex_1().min_h_0().size_full();
        let fit = ((f32::from(w.viewport_size().width).min(1188.) - 252.) / layout.width)
            .min((f32::from(w.viewport_size().height).min(838.) - 286.) / layout.height)
            .clamp(0.38, 1.25);
        if self.model.initial_scale {
            self.model.initial_scale = false;
            self.model.zoom = fit.clamp(0.68, 1.0);
        }
        let m = &self.model;
        let z = m.zoom;
        let mut header = toolbar()
            .child(self.model_table_choice(if compact { 134. } else { 168. }, cx))
            .child(choice(
                "diagram-level",
                92.,
                m.doc.level.label(),
                names(&Level::ALL, Level::label),
                cx,
                |s, i, _, cx| {
                    let _ = s.revise(
                        |d| {
                            d.level = Level::ALL[i];
                            Ok(())
                        },
                        cx,
                    );
                },
            ))
            .child(
                tool("new-entity", I::Plus, "新表")
                    .on_click(cx.listener(|s, _, _, cx| s.create_entity(cx))),
            )
            .child(
                tool("edit-entity", I::Pencil, "编辑")
                    .disabled(m.doc.entities.is_empty())
                    .on_click(cx.listener(|s, _, _, cx| s.model_stage(Stage::Fields, cx))),
            )
            .child(div().flex_1())
            .child(
                icon_btn("autolayout", I::LayoutGrid, "按关系自动布局").on_click(cx.listener(
                    |s, _, _, cx| {
                        let _ = s.revise(
                            |d| {
                                d.layout();
                                Ok(())
                            },
                            cx,
                        );
                        s.model.pan.set_offset(point(px(0.), px(0.)));
                    },
                )),
            );
        let zooms = [0.5, 0.68, 0.86, 1., 1.15, 1.35, 1.6];
        header = header.child(choice(
            "zoom-model",
            84.,
            format!("{:.0}%", z * 100.),
            std::iter::once("适应画布".to_string())
                .chain(zooms.iter().map(|z| format!("{:.0}%", z * 100.)))
                .collect(),
            cx,
            move |s, n, _, _| {
                s.model.zoom = if n == 0 { fit } else { zooms[n - 1] };
                if n == 0 {
                    s.model.pan.set_offset(point(px(0.), px(0.)))
                } else {
                    s.model.center_selected()
                }
            },
        ));
        out = out.child(header);
        if m.doc.entities.is_empty() {
            return out.child(
                column()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(glyph(I::Network, 28.).text_color(soft_icon()))
                    .child(div().font_semibold().child("开始设计模型"))
                    .child(caption("先添加数据表，或读取当前连接的表结构。"))
                    .child(
                        row()
                            .gap_2()
                            .child(tool("pull-model", I::Database, "从数据库生成").on_click(
                                cx.listener(|s, _, _, cx| s.model_action(Action::Reverse, 0, cx)),
                            ))
                            .child(tool("subset-model", I::ListChecks, "选表生成").on_click(
                                cx.listener(|s, _, _, cx| s.model_action(Action::Subset, 0, cx)),
                            ))
                            .child(tool("import-model", I::FileUp, "从文件导入").on_click(
                                cx.listener(|s, _, _, cx| s.model_action(Action::Import, 0, cx)),
                            )),
                    ),
            );
        }
        let mut surface = div()
            .relative()
            .id("diagram-surface")
            .flex_shrink_0()
            .w(px(layout.width * z + 48.))
            .h(px(layout.height * z + 48.))
            .child(edges(&mut layout, m.current, z))
            .on_drag_move(
                cx.listener(|s, e: &DragMoveEvent<DragEntity>, _, cx| s.move_entity(e, cx)),
            );
        for node in layout.nodes {
            let i = node.id;
            let active = m.current == i;
            let drag = DragEntity {
                index: i,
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
                .border_color(if active { accent() } else { line() })
                .rounded(px(7. * z))
                .bg(paper())
                .overflow_hidden()
                .cursor_pointer()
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
                        .h(px(HEADER * z))
                        .px(px(10. * z))
                        .gap(px(6. * z))
                        .flex_shrink_0()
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
                box_ = box_.child(
                    row()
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
                        ),
                )
            }
            surface = surface.child(box_);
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
                .horizontal_scrollbar(&m.pan),
        )
        .child(
            table_header()
                .child(cell(0., m.doc.info()))
                .child(caption(if m.dirty {
                    "会话草稿 · 保存后写入本机"
                } else {
                    "拖动表头移动，双击编辑字段"
                })),
        )
    }
}
