//! A focused, two-sided graph. Edges start and end at their actual columns.
//! The center can change without opening tabs or running a new schema query.
use super::*;
use crate::{
    db::erd::ErDiagram,
    i18n::{tf, tr},
};

const TITLE: f32 = 37.;
const FIELD: f32 = 26.;
const PAD: f32 = 22.;
const SPACE: f32 = 22.;

struct Node<'a> {
    table: &'a TableSchema,
    x: f32,
    y: f32,
    center: bool,
}

impl Node<'_> {
    fn field_y(&self, name: &str) -> f32 {
        let Some(index) = self.table.columns.iter().position(|c| c.name == name) else {
            return self.y + TITLE / 2.;
        };
        self.y + TITLE + FIELD * (index as f32 + 0.5)
    }
}
fn height(table: &TableSchema) -> f32 {
    TITLE + FIELD * table.columns.len() as f32 + 4.
}
fn stack_height(tables: &[&TableSchema]) -> f32 {
    tables.iter().map(|table| height(table)).sum::<f32>()
        + SPACE * tables.len().saturating_sub(1) as f32
}
struct Edge {
    from: (f32, f32),
    to: (f32, f32),
    primary: bool,
}

struct Map<'a> {
    nodes: Vec<Node<'a>>,
    edges: Vec<Edge>,
    card: f32,
    width: f32,
    height: f32,
}

fn layout<'a>(diagram: &'a ErDiagram, focus: &str, width: f32) -> Option<Map<'a>> {
    let focus = diagram
        .tables
        .iter()
        .find(|t| t.name == focus)
        .or_else(|| diagram.tables.first())?;
    let mut incoming = BTreeSet::new();
    let mut outgoing = BTreeSet::new();
    for fk in &diagram.relationships {
        if fk.to_table == focus.name && fk.from_table != focus.name {
            incoming.insert(fk.from_table.as_str());
        }
        if fk.from_table == focus.name && fk.to_table != focus.name {
            outgoing.insert(fk.to_table.as_str());
        }
    }
    let left = diagram
        .tables
        .iter()
        .filter(|t| incoming.contains(t.name.as_str()))
        .collect::<Vec<_>>();
    let right = diagram
        .tables
        .iter()
        .filter(|t| outgoing.contains(t.name.as_str()) && !incoming.contains(t.name.as_str()))
        .collect::<Vec<_>>();
    let width = width.max(827.);
    let gap = (width * 0.087).clamp(62., 118.);
    let card = ((width - 2. * (PAD + gap)) / 3.).min(325.);
    let mid = (width - card) / 2.;
    let height = height(focus)
        .max(stack_height(&left))
        .max(stack_height(&right))
        .max(290.)
        + 2. * PAD;
    let mut nodes = vec![Node {
        table: focus,
        x: mid,
        y: (height - self::height(focus)) / 2.,
        center: true,
    }];
    for (x, group) in [(mid - gap - card, left), (mid + gap + card, right)] {
        let mut y = (height - stack_height(&group)) / 2.;
        for table in group {
            nodes.push(Node {
                table,
                x,
                y,
                center: false,
            });
            y += self::height(table) + SPACE;
        }
    }
    let mut edges = Vec::new();
    for fk in &diagram.relationships {
        if fk.to_table != focus.name && fk.from_table != focus.name {
            continue;
        }
        let Some(a) = nodes.iter().find(|n| n.table.name == fk.from_table) else {
            continue;
        };
        let Some(b) = nodes.iter().find(|n| n.table.name == fk.to_table) else {
            continue;
        };
        edges.push(Edge {
            from: (
                a.x + if a.x <= b.x { card } else { 0. },
                a.field_y(&fk.from_column),
            ),
            to: (
                b.x + if a.x >= b.x { card } else { 0. },
                b.field_y(&fk.to_column),
            ),
            primary: a.center,
        });
    }
    Some(Map {
        nodes,
        edges,
        width,
        height,
        card,
    })
}

fn draw_edges(edges: Vec<Edge>) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            for edge in edges {
                let p = |x: f32, y: f32| bounds.origin + point(px(x), px(y));
                let (x, y) = edge.from;
                let (dx, dy) = edge.to;
                let offset = if (x - dx).abs() < 1. {
                    52.
                } else {
                    (dx - x) * 0.62
                };
                let mut path = PathBuilder::stroke(px(1.6));
                path.move_to(p(x, y));
                path.cubic_bezier_to(
                    p(dx, dy),
                    p(x + offset, y),
                    p(if x == dx { dx + offset } else { dx - offset }, dy),
                );
                let dir = if x < dx { -1. } else { 1. };
                path.move_to(p(dx + dir * 7., dy - 4.));
                path.line_to(p(dx, dy));
                path.line_to(p(dx + dir * 7., dy + 4.));
                if let Ok(path) = path.build() {
                    window.paint_path(
                        path,
                        if edge.primary {
                            tone(0x279688, 0x59bcae)
                        } else {
                            tone(0x6687bd, 0x859fcb)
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

impl Workspace {
    pub(super) fn relationships(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let active = self.selected_table.lock().clone().unwrap_or_default();
        let focus = self.diagram_focus.as_deref().unwrap_or(&active);
        let guard = self.er_diagram.lock();
        let Some(diagram) = guard.as_ref() else {
            let status = self.notice.lock().clone();
            return column()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .child(glyph(I::Network, 26.).text_color(muted()))
                .child(div().text_sm().text_color(subtext()).child(status))
                .child(
                    tool("refresh-diagram", I::RefreshCw, tr("重新生成"))
                        .on_click(cx.listener(|s, _, _, cx| s.generate_er_diagram(cx))),
                );
        };
        let Some(map) = layout(diagram, focus, width) else {
            return row()
                .p_5()
                .text_sm()
                .text_color(muted())
                .child(tr("没有可绘制的数据表"));
        };
        let focus = map.nodes[0].table.name.clone();
        let owner = cx.entity();
        let tables = diagram
            .tables
            .iter()
            .map(|t| t.name.clone())
            .collect::<Vec<_>>();
        let picker = Button::new("diagram-pick")
            .small()
            .label(focus.clone())
            .icon(glyph(I::Table2, 14.))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for table in &tables {
                    let name = table.clone();
                    menu = menu.item(
                        option_item(&owner, name.clone(), move |s, _, cx| {
                            s.diagram_focus = Some(name.clone());
                            cx.notify();
                        })
                        .checked(&focus == table),
                    );
                }
                menu
            });
        let top = row()
            .px_3()
            .gap_2()
            .h(px(46.))
            .flex_shrink_0()
            .bg(paper())
            .border_b_1()
            .border_color(line())
            .text_size(px(12.))
            .text_color(muted())
            .child(tr("中心表"))
            .child(picker)
            .when(width > 650., |r| {
                r.child(separator()).child(tf!(
                    "共 {} 张表 · 当前 {} 条外键关系",
                    "Tables: {} · Foreign keys shown: {}",
                    diagram.tables.len(),
                    map.edges.len()
                ))
            })
            .child(div().flex_1())
            .when(width > 595., |r| {
                r.child(dot(info()))
                    .child(tr("引用此表"))
                    .child(dot(accent()).ml_2())
                    .child(tr("此表引用"))
            });
        let graph = div()
            .relative()
            .flex_shrink_0()
            .w(px(map.width))
            .h(px(map.height))
            .bg(panel())
            .child(draw_edges(map.edges))
            .children(map.nodes.iter().enumerate().map(|(i, node)| {
                let table = node.table;
                let center = node.center;
                let title = table.name.clone();
                let target = title.clone();
                column()
                    .absolute()
                    .left(px(node.x))
                    .top(px(node.y))
                    .w(px(map.card))
                    .h(px(height(table)))
                    .bg(paper())
                    .rounded(px(9.))
                    .border_1()
                    .border_color(if center { accent() } else { line() })
                    .shadow_sm()
                    .overflow_hidden()
                    .child(
                        row()
                            .h(px(TITLE - 1.))
                            .flex_shrink_0()
                            .gap_1()
                            .pl_3()
                            .pr_1()
                            .bg(if center { selected() } else { stripe() })
                            .border_b_1()
                            .border_color(line())
                            .child(glyph(I::Table2, 15.).text_color(if center {
                                accent()
                            } else {
                                info()
                            }))
                            .child(
                                div()
                                    .id(("graph-node", i))
                                    .map(pressable)
                                    .pl_1()
                                    .flex_1()
                                    .truncate()
                                    .font_semibold()
                                    .text_size(px(13.))
                                    .cursor_pointer()
                                    .hover(|s| s.text_color(accent()))
                                    .child(title.clone())
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.diagram_focus = Some(title.clone());
                                        cx.notify();
                                    })),
                            )
                            .child(
                                icon_btn(("browse-graph", i), I::ArrowUpRight, tr("打开表数据"))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.open_sidebar_table(&target, w, cx)
                                    })),
                            ),
                    )
                    .children(table.columns.iter().map(|col| {
                        let fk = table.foreign_keys.iter().any(|f| f.column == col.name);
                        row()
                            .h(px(FIELD))
                            .flex_shrink_0()
                            .gap_2()
                            .px_3()
                            .text_size(px(12.))
                            .hover(|s| s.bg(hover()))
                            .child(if col.primary_key {
                                glyph(I::KeyRound, 13.).text_color(warning())
                            } else if fk {
                                glyph(I::Link2, 13.).text_color(info())
                            } else {
                                glyph(I::Minus, 11.).text_color(soft_icon())
                            })
                            .child(div().flex_1().truncate().child(col.name.clone()))
                            .child(
                                div()
                                    .max_w(px(map.card * 0.42))
                                    .text_size(px(11.))
                                    .text_color(muted())
                                    .truncate()
                                    .child(col.data_type.clone()),
                            )
                    }))
            }));
        column()
            .size_full()
            .bg(panel())
            .child(top)
            .child(div().min_h_0().flex_1().child(graph.overflow_scrollbar()))
            .child(
                row()
                    .h(px(35.))
                    .px_3()
                    .gap_2()
                    .bg(paper())
                    .border_t_1()
                    .border_color(line())
                    .text_xs()
                    .text_color(muted())
                    .child(glyph(I::KeyRound, 13.).text_color(warning()))
                    .child(tr("主键"))
                    .child(glyph(I::Link2, 13.).text_color(info()))
                    .child(tr("外键"))
                    .child(separator())
                    .child(
                        div()
                            .truncate()
                            .child(tr("点击表名切换中心，箭头指向被引用的字段")),
                    ),
            )
    }
}
