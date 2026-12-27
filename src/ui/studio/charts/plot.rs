//! Native rendering and picking share the same vector scene as SVG export.
use std::cell::Cell;

use dbtools::charts::{
    Datum, Detail,
    scene::{HEIGHT, Hit, Ink, Point as Coordinate, Scene, WIDTH, group_name, short},
};

use super::*;
use crate::i18n::{tf, tr};

/// Text does not shrink with a small chart. Below this height the value above a bar touches it.
pub(super) const LEAST_HEIGHT: f32 = 230.;

fn color(ink: Ink) -> Rgba {
    tone(ink.color(false), ink.color(true))
}

#[derive(Default)]
struct Viewport {
    bounds: Cell<Bounds<Pixels>>,
    hovered: Cell<Option<Hit>>,
}

impl Viewport {
    fn pick(&self, scene: &Scene, position: Point<Pixels>) -> Option<Hit> {
        let bounds = self.bounds.get();
        let (width, height) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        if width <= 0. || height <= 0. || !bounds.contains(&position) {
            return None;
        }
        let x = f32::from(position.x - bounds.origin.x) * WIDTH / width;
        let y = f32::from(position.y - bounds.origin.y) * HEIGHT / height;
        scene.datum_at((x, y))
    }
}

pub(in crate::ui) fn plot(g: &Graph, height: Option<f32>) -> Stateful<Div> {
    let viewport = Rc::new(Viewport::default());
    render_plot(g, Rc::new(g.scene()), viewport, height)
}

pub(super) fn plot_clickable(
    g: &Graph,
    height: Option<f32>,
    on_pick: impl Fn(Hit, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let scene = Rc::new(g.scene());
    let viewport = Rc::new(Viewport::default());
    render_plot(g, scene.clone(), viewport.clone(), height).on_click(move |event, window, cx| {
        if let Some(rank) = viewport.pick(&scene, event.position()) {
            on_pick(rank, window, cx);
        }
    })
}

fn render_plot(
    g: &Graph,
    scene: Rc<Scene>,
    viewport: Rc<Viewport>,
    height: Option<f32>,
) -> Stateful<Div> {
    let view = viewport.clone();
    let hit = scene.clone();
    let points = g.points.clone();
    let metrics = g.metrics();
    let keep_ratio = matches!(
        g.spec.kind,
        Kind::Radar | Kind::Pie | Kind::Ring | Kind::Gauge | Kind::Polar | Kind::Score
    );
    div()
        .id(("chart-plot", g.identity))
        .role(Role::Image)
        .aria_label(format!(
            "{} · {} · {}",
            g.spec.kind.label(),
            g.title,
            g.annotation()
        ))
        .relative()
        .w_full()
        .when(keep_ratio, |r| r.aspect_ratio(WIDTH / HEIGHT))
        .when(height.is_none() && !keep_ratio, |r| {
            // The least height would widen a plot that has the ratio itself. A spacer with the
            // ratio only makes it taller.
            r.min_h(px(LEAST_HEIGHT))
                .child(div().w_full().aspect_ratio(WIDTH / HEIGHT))
        })
        .when_some(height, |r, h| {
            if keep_ratio {
                r.max_w(px(h * WIDTH / HEIGHT))
            } else {
                r.h(px(h))
            }
        })
        .flex_shrink_0()
        .on_mouse_move(move |event, window, _| {
            let rank = view.pick(&hit, event.position);
            if view.hovered.replace(rank) != rank {
                window.refresh();
            }
        })
        .on_hover(|hovered, window, _| {
            if !*hovered {
                window.refresh();
            }
        })
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    viewport.bounds.set(bounds);
                    let cursor = window.mouse_position();
                    let rank = viewport.pick(&scene, cursor);
                    viewport.hovered.set(rank);
                    paint_scene(&scene, bounds, rank, window, cx);
                    if let Some(hit) = rank
                        && let Some(d) = points.get(hit.rank)
                    {
                        paint_readout(&metrics, d, hit, bounds, cursor, window, cx);
                    }
                },
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
}

fn paint_scene(
    scene: &Scene,
    bounds: Bounds<Pixels>,
    hovered: Option<Hit>,
    win: &mut Window,
    cx: &mut App,
) {
    let sx = f32::from(bounds.size.width) / WIDTH;
    let sy = f32::from(bounds.size.height) / HEIGHT;
    if sx <= 0. || sy <= 0. {
        return;
    }
    let p = |(x, y): Coordinate| bounds.origin + point(px(sx * x), px(sy * y));
    let marker = sx.min(sy);
    for path in &scene.paths {
        let p = |at: Coordinate| match path.center {
            Some(c) => p(c) + point(px(marker * (at.0 - c.0)), px(marker * (at.1 - c.1))),
            None => p(at),
        };
        let Some((first, rest)) = path.points.split_first() else {
            continue;
        };
        let mut builder = if path.stroke > 0. {
            PathBuilder::stroke(px((path.stroke * sx.min(sy)).max(0.8)))
        } else {
            PathBuilder::fill()
        };
        builder.move_to(p(*first));
        for xy in rest {
            builder.line_to(p(*xy))
        }
        if path.stroke <= 0. {
            builder.close()
        }
        if let Ok(shape) = builder.build() {
            let dim = if hovered.is_some() && path.datum.is_some() && path.datum != hovered {
                0.66
            } else {
                1.
            };
            win.paint_path(
                shape,
                Hsla::from(color(path.ink)).opacity(path.opacity * dim),
            );
        }
    }
    for l in &scene.labels {
        let rem = f32::from(win.rem_size());
        let scale = sx.min(sy);
        let height = px(if l.size > 17. {
            (scale * l.size).clamp(rem * 0.8, rem * 2.4)
        } else {
            (scale * l.size).clamp(rem * 0.69, rem * 0.875)
        });
        let shape = |text: &str| {
            let mut run = win.text_style().to_run(text.len());
            run.color = color(l.ink).into();
            if l.size >= 18. {
                run.font.weight = FontWeight::SEMIBOLD
            }
            win.text_system()
                .shape_line(text.to_owned().into(), height, &[run], None)
        };
        let shaped = match &l.whole {
            Some((name, room)) => fit(name, px(sx * room), shape),
            None => shape(&l.text),
        };
        let mut at = p(l.at);
        if let Some(end) = l.bar_end {
            let end = p((l.at.0, end)).y;
            let clear = height * 0.5 + px(3.);
            at.y = if at.y < end {
                at.y.min(end - clear)
            } else {
                at.y.max(end + clear)
            };
        }
        let origin = at - point(shaped.width * l.anchor, height * 0.5);
        let _ = shaped.paint(origin, height, TextAlign::Left, None, win, cx);
    }
}

/// Shapes as much of a name as the room takes, with an ellipsis where it is cut.
fn fit(name: &str, room: Pixels, shape: impl Fn(&str) -> ShapedLine) -> ShapedLine {
    let mut line = shape(name);
    let mut kept = name.chars().count();
    while line.width > room && kept > 1 {
        // The share of the room gives a first guess, and single steps do the rest.
        let share = (kept as f32 * (room / line.width)).ceil() as usize;
        kept = share.clamp(1, kept - 1);
        let cut = name.chars().take(kept).collect::<String>();
        line = shape(&format!("{}…", cut.trim_end()));
    }
    line
}

fn paint_readout(
    metrics: &[String],
    d: &Datum,
    hit: Hit,
    bounds: Bounds<Pixels>,
    cursor: Point<Pixels>,
    win: &mut Window,
    cx: &mut App,
) {
    let rem = win.rem_size();
    let pad = rem * 0.6;
    let text_size = rem * 0.75;
    let row_height = rem * 1.15;
    let header = if let Some(count) = hit.series.and_then(|ix| d.cell_counts.get(ix)) {
        tf!(
            "{}  ·  {} / {} 行",
            "{}  ·  {} / {} rows",
            short(&d.label, 26),
            count,
            d.count
        )
    } else {
        tf!(
            "{}  ·  {} 行",
            "{}  ·  Rows: {}",
            short(&d.label, 26),
            d.count
        )
    };
    let mut lines = vec![header];
    lines.extend(
        metrics
            .iter()
            .zip(d.values(true))
            .enumerate()
            .filter(|(i, _)| {
                d.cells.is_empty() || hit.series.is_some_and(|ix| ix == *i) || *i == d.cells.len()
            })
            .map(|(_, (k, v))| format!("{}    {v}", short(k, 26))),
    );
    let mut width = Pixels::ZERO;
    let shaped = lines
        .into_iter()
        .enumerate()
        .map(|(i, text)| {
            let mut run = win.text_style().to_run(text.len());
            run.color = if i == 0 { ink() } else { subtext() }.into();
            if i == 0 {
                run.font.weight = FontWeight::SEMIBOLD;
            }
            let line = win
                .text_system()
                .shape_line(text.into(), text_size, &[run], None);
            width = width.max(line.width);
            line
        })
        .collect::<Vec<_>>();
    let size = size(
        width + pad * 2.,
        row_height * shaped.len() as f32 + pad * 2.,
    );
    if size.width > bounds.size.width || size.height > bounds.size.height {
        return;
    }
    let left = if cursor.x + rem + size.width <= bounds.right() {
        cursor.x + rem
    } else {
        (cursor.x - rem - size.width).max(bounds.left())
    };
    let top = (cursor.y - size.height * 0.5).clamp(bounds.top(), bounds.bottom() - size.height);
    let rect = Bounds::new(point(left, top), size);
    win.paint_quad(
        fill(rect, paper())
            .corner_radii(rem * 0.38)
            .border_widths(px(1.))
            .border_color(line()),
    );
    for (i, text) in shaped.into_iter().enumerate() {
        let origin = rect.origin + point(pad, pad + row_height * i as f32);
        let _ = text.paint(origin, row_height, TextAlign::Left, None, win, cx);
    }
}

fn series_color(kind: Kind, p: &Datum) -> Ink {
    if let Detail::Candle { open, .. } = p.detail {
        return if p.value < open {
            Ink::Negative
        } else {
            Ink::Series(0)
        };
    }
    if matches!(
        kind,
        Kind::Ring
            | Kind::Pie
            | Kind::Radar
            | Kind::Funnel
            | Kind::Gauge
            | Kind::Polar
            | Kind::Pyramid
            | Kind::Treemap
            | Kind::Score
    ) {
        Ink::Series(p.rank)
    } else if p.value < 0. && !matches!(kind, Kind::DualAxis | Kind::BoxPlot) {
        Ink::Negative
    } else {
        Ink::Series(0)
    }
}

fn table_line(graph: &Graph, point: Option<&Datum>, is_total: bool) -> Div {
    let row = if point.is_none() {
        table_header()
    } else {
        table_row().h_8()
    };
    let label = point.map_or_else(
        || {
            graph
                .fields
                .get(graph.spec.group)
                .cloned()
                .unwrap_or_default()
        },
        |p| group_name(&p.label).to_owned(),
    );
    let mut metrics = point.map_or_else(|| graph.metrics(), |p| p.values(true));
    if point.is_none()
        && !graph.series.is_empty()
        && let Some(last) = metrics.last_mut()
    {
        *last = graph.spec.metric.label().to_owned();
    }
    let count = point.map_or_else(
        || {
            if graph.spec.kind == Kind::DualAxis {
                tr("左轴行数").to_owned()
            } else {
                tr("参与行数").to_owned()
            }
        },
        |p| p.count.to_string(),
    );
    let column = |text: String| div().flex_1().min_w_0().truncate().text_right().child(text);
    row.child(div().w_6().text_color(muted()).child(if is_total {
        "∑".into()
    } else {
        point.map_or_else(|| "#".into(), |p| p.rank.saturating_add(1).to_string())
    }))
    .child(div().w_2().when_some(point, |d, p| {
        d.child(dot(color(series_color(graph.spec.kind, p))))
    }))
    // Names are longer than numbers.
    .child(
        div()
            .flex_1()
            .flex_grow(1.6)
            .min_w_0()
            .truncate()
            .child(label),
    )
    .children(metrics.into_iter().map(column))
    .child(
        div()
            .w(rems(if graph.spec.kind == Kind::DualAxis {
                5.6
            } else {
                4.
            }))
            .flex_shrink_0()
            .text_right()
            .child(count),
    )
}

pub(super) fn data_table(graph: &Graph) -> Div {
    let table = column()
        .flex_shrink_0()
        .child(table_line(graph, None, false))
        .children(
            graph
                .points
                .iter()
                .map(|p| table_line(graph, Some(p), false)),
        )
        .when_some(graph.rollup.as_ref(), |t, p| {
            t.child(table_line(graph, Some(p), true).font_semibold().bg(panel()))
        });
    let numbers = graph.metrics().len();
    if numbers < 3 {
        return table;
    }
    // Series are named by their values, which are shorter than the names of statistics.
    let number = if graph.series.is_empty() { 6.2 } else { 4.75 };
    let width = 14.5 + numbers as f32 * number;
    column().flex_shrink_0().child(
        div()
            .id(("series-table", graph.identity))
            .w_full()
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .child(table.w_full().min_w(rems(width))),
    )
}
