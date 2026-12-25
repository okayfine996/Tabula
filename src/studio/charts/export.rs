use std::fmt::Write;

use super::{
    Graph,
    board::Page,
    note::Style,
    scene::{HEIGHT, WIDTH, short},
};
use crate::{
    i18n::{tf, tr},
    studio::html,
};

fn xml(s: &str) -> String {
    html(
        &s.chars()
            .filter(|c| {
                matches!(c, '\t' | '\n' | '\r') || *c >= ' ' && *c != '\u{fffe}' && *c != '\u{ffff}'
            })
            .collect::<String>(),
    )
}
const CARD_HEIGHT: f32 = HEIGHT + 68.;

impl Graph {
    pub fn svg(&self) -> String {
        self.graphic(0., 0., false)
    }

    fn graphic(&self, x: f32, y: f32, nested: bool) -> String {
        let place = if nested {
            format!(r#"x="{x}" y="{y}" width="{WIDTH}" height="{CARD_HEIGHT}""#)
        } else {
            String::new()
        };
        let mut out = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" role="img" {place} viewBox="0 0 {WIDTH} {CARD_HEIGHT}" font-family="system-ui,sans-serif">
<title>{}</title><desc>{}</desc><rect width="100%" height="100%" fill="#fff"/>
<text x="16" y="26" font-size="18" font-weight="600" fill="#233244">{}</text>
<text x="16" y="48" font-size="12" fill="#566577">{}</text>
<g transform="translate(0 60)">"##,
            xml(&self.title),
            xml(&self.annotation()),
            xml(&short(&self.title, 55)),
            xml(&short(
                &format!("{} · {}", self.spec.kind.label(), self.annotation()),
                80
            ))
        );
        let s = self.scene();
        for path in s.paths {
            let color = path.ink.color(false);
            let _ = write!(out, r#"<path opacity="{:.3}" d=""#, path.opacity);
            for (i, (x, y)) in path.points.iter().enumerate() {
                let _ = write!(out, "{}{x:.2} {y:.2}", if i == 0 { 'M' } else { 'L' });
            }
            if path.stroke > 0. {
                let _ = write!(
                    out,
                    r##"" fill="none" stroke="#{color:06x}" stroke-width="{}">"##,
                    path.stroke
                );
            } else {
                let _ = write!(out, r##"Z" fill="#{color:06x}">"##);
            }
            if let Some(p) = path.datum.and_then(|i| self.points.get(i.rank)) {
                let _ = write!(out, "<title>{}</title>", xml(&self.value_label(p)));
            }
            out.push_str("</path>\n");
        }
        for l in s.labels {
            let anchor = if l.anchor == 0. {
                "start"
            } else if l.anchor == 1. {
                "end"
            } else {
                "middle"
            };
            let _ = writeln!(
                out,
                r##"<text x="{:.2}" y="{:.2}" text-anchor="{anchor}" dominant-baseline="central" font-size="{}" fill="#{:06x}">{}</text>"##,
                l.at.0,
                l.at.1,
                l.size,
                l.ink.color(false),
                xml(&l.text)
            );
        }
        out.push_str("</g></svg>");
        out
    }
}
impl Page {
    fn notes(&self) -> Vec<String> {
        self.filters
            .iter()
            .map(|f| f.summary())
            .chain(self.slicers.iter().filter_map(|s| s.summary()))
            .collect()
    }

    pub(crate) fn svg(&self) -> String {
        let cols = if self.charts.len() > 1 { 2 } else { 1 };
        let notes = self.notes();
        let text = self.note.print_lines(cols);
        let top = 62. + notes.len() as f32 * 20. + text.len() as f32 * 22.;
        let width = cols as f32 * (WIDTH + 18.) + 18.;
        let height = top + self.charts.len().div_ceil(cols) as f32 * (CARD_HEIGHT + 18.);
        let mut out = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" role="img" viewBox="0 0 {width} {height}" font-family="system-ui,sans-serif">
<title>{}</title><rect width="100%" height="100%" fill="#f4f6f8"/>
<text x="20" y="38" font-size="22" font-weight="600" fill="#233244">{}</text>"##,
            xml(&self.name),
            xml(&short(&self.name, 52 * cols))
        );
        for (i, note) in notes.iter().enumerate() {
            let y = 60. + i as f32 * 20.;
            let _ = writeln!(
                out,
                r##"<text x="20" y="{y}" font-size="13" fill="#566577">{}</text>"##,
                xml(&short(note, 84 * cols))
            );
        }
        for (i, (style, line)) in text.iter().enumerate() {
            let y = 60. + notes.len() as f32 * 20. + i as f32 * 22.;
            let (size, weight, color) = match style {
                Style::Heading => (16, 600, "#233244"),
                Style::Quote | Style::Code => (13, 400, "#116f64"),
                Style::Paragraph => (13, 400, "#43546a"),
            };
            let _ = writeln!(
                out,
                r#"<text x="20" y="{y}" font-size="{size}" font-weight="{weight}" fill="{color}">{}</text>"#,
                xml(line)
            );
        }
        for (i, graph) in self.charts.iter().enumerate() {
            let x = 18. + (i % cols) as f32 * (WIDTH + 18.);
            let y = top + (i / cols) as f32 * (CARD_HEIGHT + 18.);
            out.push_str(&graph.graphic(x, y, true));
        }
        out.push_str("</svg>");
        out
    }

    pub fn html(&self) -> String {
        let title = html(&self.name);
        let mut out = format!(
            r#"<!doctype html><html lang="zh"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>{title} · Tabula</title>"#
        );
        out.push_str(r#"<style>
body{background:#f4f6f8;color:#203044;margin:2.5vw;font:15px/1.5 system-ui,sans-serif}
main{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,530px),1fr));gap:16px;align-items:start}
h1{font-size:24px}h2{font-size:18px}pre,code{white-space:pre-wrap;overflow-wrap:anywhere}blockquote{margin-left:0;border-left:3px solid #116f64;padding-left:12px;color:#116f64}article{background:white;border:1px solid #dce3e6;border-radius:10px;padding:14px;break-inside:avoid}
svg,table{width:100%}summary{color:#116f64;cursor:pointer}table{border-collapse:collapse;font-variant-numeric:tabular-nums}
th,td{padding:6px;text-align:right;border-bottom:1px solid #dce3e6;overflow-wrap:anywhere}th:first-child,td:first-child{text-align:left}
@media print{body{background:white}main{display:block}article{margin-bottom:12px}details:not([open]){display:none}}</style>"#);
        let _ = write!(out, "<h1>{title}</h1>");
        let notes = self.notes();
        if !notes.is_empty() {
            let rules = notes
                .iter()
                .map(|f| html(f))
                .collect::<Vec<_>>()
                .join("　·　");
            let _ = write!(
                out,
                "{}",
                tf!("<p>本页筛选　{rules}</p>", "<p>Page filters　{rules}</p>")
            );
        }
        out.push_str(&self.note.html());
        out.push_str("<main>");
        for graph in &self.charts {
            let linked = self.linked(graph);
            let note = if !graph.live() {
                tr("查询快照").to_owned()
            } else {
                tf!(
                    "{} 行参与 · 匹配 {linked} 个筛选条件",
                    "Rows used: {} · Filters matched: {linked}",
                    graph.used
                )
            };
            let _ = write!(
                out,
                "{}",
                tf!(
                    "<article><small>{note}</small>{}<details><summary>汇总数据 · \
                     {}</summary><table><thead><tr>",
                    "<article><small>{note}</small>{}<details><summary>Summary data · \
                     {}</summary><table><thead><tr>",
                    graph.svg(),
                    html(&graph.updated)
                )
            );
            for title in graph.column_titles() {
                let _ = write!(out, "<th>{}</th>", html(&title));
            }
            out.push_str("</tr></thead><tbody>");
            for p in graph.points.iter().chain(&graph.rollup) {
                out.push_str("<tr>");
                for value in p.record(true) {
                    let _ = write!(out, "<td>{}</td>", html(&value));
                }
                out.push_str("</tr>");
            }
            out.push_str("</tbody></table></details></article>");
        }
        out.push_str("</main></html>");
        out
    }
}

#[cfg(test)]
mod tests {
    use anyhow::{Context, Result};
    use roxmltree::Document;

    use crate::studio::{
        charts::{Kind, Spec, board::Board},
        demo,
        graphics::{FileKind, render_graphic},
    };

    #[tokio::test]
    async fn test_should_export_all_dashboard_cards_and_escape_labels_in_every_format() -> Result<()>
    {
        let db = demo().await?;
        let sample = db.sample("orders", 1000).await?;
        let mut board = Board::default();
        let mut spec = Spec::suggest(&sample);
        for kind in [Kind::DualAxis, Kind::BoxPlot, Kind::Candlestick] {
            spec.kind = kind;
            let chart = spec.plot(&sample, None, 1000, "收入 <2026> & 成本")?;
            board.add("季报 <script>", chart)?;
        }
        let page = board.pages.first_mut().context("missing page")?;
        page.note = "# 季度摘要\n\n**交易金额** & 订单".to_owned().try_into()?;
        assert!(page.html().contains("<strong>交易金额</strong> &amp; 订单"));
        let svg = page.svg();
        let doc = Document::parse(&svg)?;
        assert_eq!(
            doc.descendants().filter(|n| n.has_tag_name("svg")).count(),
            4
        );
        assert!(svg.contains("&lt;script&gt;"));
        assert!(svg.contains("季度摘要") && svg.contains("交易金额 &amp; 订单"));
        assert!(!svg.contains("<script>"));
        assert!(page.html().contains("下四分位"));
        assert!(page.html().contains("右轴行数"));
        let png = render_graphic(FileKind::Png, svg.clone())?;
        assert!(png.starts_with(b"\x89PNG"));
        assert!(png.len() > 8192);
        let pdf = render_graphic(FileKind::Pdf, svg)?;
        assert!(pdf.starts_with(b"%PDF-"));
        Ok(())
    }
}
