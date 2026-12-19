use dbtools::charts::scene::{HEIGHT, Ink, Point as Coordinate, WIDTH};

use super::*;

fn color(ink: Ink) -> Rgba {
    tone(ink.color(false), ink.color(true))
}

/// The same scene supplies vector paths to the workbench and the SVG file.
pub fn plot(g: &Graph) -> Div {
    let scene = g.scene();
    div()
        .relative()
        .w_full()
        .aspect_ratio(WIDTH / HEIGHT)
        .flex_shrink_0()
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, win, cx| {
                    let sx = f32::from(bounds.size.width) / WIDTH;
                    let sy = f32::from(bounds.size.height) / HEIGHT;
                    if sx <= 0. || sy <= 0. {
                        return;
                    }
                    let p = |(x, y): Coordinate| bounds.origin + point(px(sx * x), px(sy * y));
                    for path in &scene.paths {
                        let Some((first, rest)) = path.points.split_first() else {
                            continue;
                        };
                        let mut builder = if path.stroke > 0. {
                            PathBuilder::stroke(px((path.stroke * sx).max(0.8)))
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
                            win.paint_path(
                                shape,
                                Hsla::from(color(path.ink)).opacity(path.opacity),
                            );
                        }
                    }
                    for l in &scene.labels {
                        let height = px((sx * l.size).clamp(10., 36.));
                        let mut run = win.text_style().to_run(l.text.len());
                        run.color = color(l.ink).into();
                        if l.size >= 18. {
                            run.font.weight = FontWeight::SEMIBOLD
                        }
                        let shaped = win.text_system().shape_line(
                            l.text.clone().into(),
                            height,
                            &[run],
                            None,
                        );
                        let origin = p(l.at) - point(shaped.width * l.anchor, height * 0.5);
                        let _ = shaped.paint(origin, height, TextAlign::Left, None, win, cx);
                    }
                },
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
}
pub fn data_table(graph: &Graph) -> Div {
    let mut list = column().flex_shrink_0().child(
        table_header()
            .child(cell(26., "#"))
            .child(cell(0., graph.fields[graph.spec.group].clone()))
            .child(cell(
                178.,
                if graph.spec.metric == Metric::Count {
                    "行数".into()
                } else {
                    format!(
                        "{} · {}",
                        graph.fields[graph.spec.measure],
                        graph.spec.metric.label()
                    )
                },
            ))
            .child(cell(80., "参与行数")),
    );
    for p in &graph.points {
        let tint = if matches!(
            graph.spec.kind,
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
        } else if p.value < 0. {
            Ink::Negative
        } else {
            Ink::Series(0)
        };
        list = list.child(
            table_row()
                .h(px(32.))
                .child(cell(26., (p.rank + 1).to_string()).text_color(muted()))
                .child(dot(color(tint)))
                .child(cell(0., p.label.clone()))
                .child(cell(178., decimal(p.value)))
                .child(cell(80., p.count.to_string())),
        );
    }
    list
}
