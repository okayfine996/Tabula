use std::fmt::Write;

use super::{
    Graph,
    board::Page,
    decimal,
    scene::{HEIGHT, WIDTH, short},
};
use crate::studio::html;

fn xml(s: &str) -> String {
    html(
        &s.chars()
            .filter(|c| {
                matches!(c, '\t' | '\n' | '\r') || *c >= ' ' && *c != '\u{fffe}' && *c != '\u{ffff}'
            })
            .collect::<String>(),
    )
}
impl Graph {
    pub fn svg(&self) -> String {
        let mut out = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" role="img" viewBox="0 0 {WIDTH} {}" font-family="system-ui,sans-serif">
<title>{}</title><desc>{}</desc><rect width="100%" height="100%" fill="#fff"/>
<text x="16" y="26" font-size="18" font-weight="600" fill="#233244">{}</text>
<text x="16" y="48" font-size="12" fill="#566577">{}</text>
<g transform="translate(0 60)">"##,
            HEIGHT + 68.,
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
            if let Some(p) = path.datum.and_then(|i| self.points.get(i)) {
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
    pub fn html(&self) -> String {
        let title = html(&self.name);
        let mut out = format!(
            r#"<!doctype html><html lang="zh"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>{title} · Tabula</title>"#
        );
        out.push_str(r#"<style>
body{background:#f4f6f8;color:#203044;margin:2.5vw;font:15px/1.5 system-ui,sans-serif}
main{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,530px),1fr));gap:16px;align-items:start}
h1{font-size:24px}article{background:white;border:1px solid #dce3e6;border-radius:10px;padding:14px;break-inside:avoid}
svg,table{width:100%}summary{color:#116f64;cursor:pointer}table{border-collapse:collapse;font-variant-numeric:tabular-nums}
th,td{padding:6px;text-align:right;border-bottom:1px solid #dce3e6;overflow-wrap:anywhere}th:first-child,td:first-child{text-align:left}
@media print{body{background:white}main{display:block}article{margin-bottom:12px}details:not([open]){display:none}}</style>"#);
        let _ = write!(out, "<h1>{title}</h1>");
        if !self.filters.is_empty() {
            let rules = self.filters.iter().map(|f| html(&f.summary())).collect::<Vec<_>>().join("　·　");
            let _ = write!(out, "<p>本页筛选　{rules}</p>");
        }
        out.push_str("<main>");
        for graph in &self.charts {
            let linked = self.linked(graph);
            let note = if graph.table.is_none() { "查询快照".to_owned() } else {
                format!("{} 行参与 · 匹配 {linked} 个筛选条件", graph.used)
            };
            let _ = write!(
                out,
                "<article><small>{note}</small>{}<details><summary>汇总数据 · \
                 {}</summary><table><thead><tr><th>分组</th><th>指标</th><th>行数</th></tr></\
                 thead><tbody>",
                graph.svg(),
                html(&graph.updated)
            );
            for p in &graph.points {
                let _ = write!(
                    out,
                    "<tr><td>{}</td><td>{}</td><td>{}</td></tr>",
                    html(&p.label),
                    decimal(p.value),
                    p.count
                );
            }
            out.push_str("</tbody></table></details></article>");
        }
        out.push_str("</main></html>");
        out
    }
}
