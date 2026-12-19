use std::fmt::Write;

use super::*;
use crate::studio::html;

pub const WIDTH: f32 = 242.;
pub const HEADER: f32 = 36.;
pub const ROW: f32 = 24.;
pub const MAX_LABEL_ROWS: usize = 40;

#[derive(Clone, Copy)]
pub enum FileKind {
    Svg,
    Png,
    Pdf,
}
impl FileKind {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Svg => "svg",
            Self::Png => "png",
            Self::Pdf => "pdf",
        }
    }
}
pub struct Drawing {
    pub width: f32,
    pub height: f32,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}
pub struct Node {
    pub id: usize,
    pub x: f32,
    pub y: f32,
    pub height: f32,
    pub title: String,
    pub tag: String,
    pub rows: Vec<Line>,
}
pub struct Line {
    pub name: String,
    pub label: String,
    pub key: &'static str,
}
pub struct Edge {
    pub from: usize,
    pub to: usize,
    pub points: [(f32, f32); 4],
}
impl Entity {
    pub(super) fn height(&self, level: Level) -> f32 {
        let count = match level {
            Level::Conceptual => usize::from(!self.note.is_empty()),
            _ => {
                self.table.columns.len().min(MAX_LABEL_ROWS)
                    + usize::from(self.table.columns.len() > MAX_LABEL_ROWS)
            }
        };
        HEADER + count as f32 * ROW + 6.
    }
    fn anchor(&self, col: &str, level: Level) -> f32 {
        if level == Level::Conceptual {
            return self.y + HEADER * 0.5;
        }
        let i = self
            .table
            .columns
            .iter()
            .position(|c| c.name == col)
            .unwrap_or(0)
            .min(MAX_LABEL_ROWS);
        self.y + HEADER + ROW * (i as f32 + 0.5)
    }
}
fn logical(c: &TableColumn) -> &'static str {
    let ty = c.data_type.to_ascii_lowercase();
    let ty = ty.split(['(', ' ']).next().unwrap_or_default();
    match ty {
        "bigint" | "integer" | "int" | "smallint" | "int2" | "int4" | "int8" | "serial"
        | "tinyint" => "整数",
        "real" | "float" | "double" | "decimal" | "numeric" | "float4" | "float8" => "数值",
        "timestamp" | "time" | "datetime" | "date" | "datetime2" => "时间",
        "boolean" | "bool" | "bit" => "布尔",
        "blob" | "bytea" | "binary" | "varbinary" => "二进制",
        "json" | "jsonb" => "JSON",
        _ => "文本",
    }
}

impl Document {
    pub fn layout(&mut self) {
        // Place referenced tables first. Cycles share a rank. Split long
        // ranks into several stacks to avoid one very tall canvas.
        let indexes = self
            .entities
            .iter()
            .enumerate()
            .map(|(i, e)| (e.table.name.as_str(), i))
            .collect::<BTreeMap<_, _>>();
        let mut deps = self
            .entities
            .iter()
            .enumerate()
            .map(|(i, e)| {
                e.table
                    .foreign_keys
                    .iter()
                    .filter_map(|f| indexes.get(f.referenced_table.as_str()).copied())
                    .filter(|&j| j != i)
                    .collect::<BTreeSet<_>>()
            })
            .collect::<Vec<_>>();
        let mut pending = (0..self.entities.len()).collect::<BTreeSet<_>>();
        let mut stacks = Vec::new();
        let max_height = (self.entities.len() as f32).sqrt().ceil().max(3.) as usize;
        while !pending.is_empty() {
            let mut batch = pending
                .iter()
                .copied()
                .filter(|&i| deps[i].is_empty())
                .collect::<Vec<_>>();
            if batch.is_empty() {
                let Some(&i) = pending.iter().min_by_key(|&&j| deps[j].len()) else {
                    break;
                };
                batch.push(i);
            }
            for &i in &batch {
                pending.remove(&i);
            }
            for &k in &pending {
                deps[k].retain(|i| pending.contains(i))
            }
            for stack in batch.chunks(max_height) {
                stacks.push(stack.to_vec())
            }
        }
        for (j, s) in stacks.into_iter().enumerate() {
            let mut y = 24.;
            for i in s {
                let e = &mut self.entities[i];
                e.x = 24. + j as f32 * (WIDTH + 82.);
                e.y = y;
                y += e.height(self.level) + 38.;
            }
        }
    }
    pub fn drawing(&self) -> Drawing {
        let mut drawing = Drawing {
            width: 256.,
            height: 120.,
            nodes: vec![],
            edges: vec![],
        };
        let names = self
            .entities
            .iter()
            .enumerate()
            .map(|(i, e)| (e.table.name.as_str(), i))
            .collect::<BTreeMap<_, _>>();
        for (i, e) in self.entities.iter().enumerate() {
            let t = &e.table;
            let mut rows = Vec::new();
            let mut joined = BTreeSet::new();
            for fk in &t.foreign_keys {
                if fk
                    .referenced_schema
                    .as_ref()
                    .is_some_and(|s| !s.is_empty() && s != &self.namespace)
                {
                    continue;
                }
                let Some(&other) = names.get(fk.referenced_table.as_str()) else {
                    continue;
                };
                if self.level == Level::Conceptual && !joined.insert(other) {
                    continue;
                }
                let parent = &self.entities[other];
                let y = e.anchor(&fk.column, self.level);
                let mut by = parent.anchor(&fk.referenced_column, self.level);
                let same = (e.x - parent.x).abs() < WIDTH + 12.;
                let left = e.x > parent.x;
                let x = if !same && left { e.x } else { e.x + WIDTH };
                let bx = if same || left {
                    parent.x + WIDTH
                } else {
                    parent.x
                };
                let (a, b) = if same {
                    let d = x.max(bx) + if i == other { 55. } else { 34. };
                    if y == by {
                        by += 14.
                    }
                    (d, d)
                } else {
                    (x + (bx - x) * 0.52, bx - (bx - x) * 0.52)
                };
                drawing.width = drawing.width.max(a.max(b) + 24.);
                drawing.edges.push(Edge {
                    from: i,
                    to: other,
                    points: [(x, y), (a, y), (b, by), (bx, by)],
                });
            }
            if self.level == Level::Conceptual {
                if !e.note.is_empty() {
                    rows.push(Line {
                        name: e.note.clone(),
                        label: String::new(),
                        key: "",
                    })
                }
            } else {
                for c in t.columns.iter().take(MAX_LABEL_ROWS) {
                    let foreign = t.foreign_keys.iter().any(|f| f.column == c.name);
                    let name = if self.level == Level::Logical {
                        self.glossary
                            .get(&c.name)
                            .or(c.comment.as_ref())
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&c.name)
                            .clone()
                    } else {
                        c.name.clone()
                    };
                    rows.push(Line {
                        name,
                        label: if self.level == Level::Logical {
                            logical(c).into()
                        } else {
                            c.data_type.clone()
                        },
                        key: if c.primary_key {
                            "PK"
                        } else if foreign {
                            "FK"
                        } else {
                            ""
                        },
                    });
                }
                if t.columns.len() > MAX_LABEL_ROWS {
                    rows.push(Line {
                        name: format!("还有 {} 个字段", t.columns.len() - MAX_LABEL_ROWS),
                        label: String::new(),
                        key: "",
                    })
                }
            }
            let title = if self.level == Level::Physical {
                t.name.clone()
            } else {
                self.glossary.get(&t.name).unwrap_or(&t.name).clone()
            };
            let tag = if e.role == Role::Table {
                format!("{}", t.columns.len())
            } else {
                e.role.label().into()
            };
            let height = e.height(self.level);
            drawing.nodes.push(Node {
                id: i,
                x: e.x,
                y: e.y,
                height,
                title,
                tag,
                rows,
            });
            drawing.width = drawing.width.max(e.x + WIDTH + 24.);
            drawing.height = drawing.height.max(e.y + height + 24.);
        }
        drawing
    }
}
fn short(text: &str, width: usize) -> String {
    let mut result = String::new();
    let mut used = 0;
    for c in text.chars() {
        used += if c.is_ascii() { 1 } else { 2 };
        if used > width {
            result.push('…');
            break;
        }
        if !c.is_control() {
            result.push(c)
        }
    }
    html(&result)
}
impl Drawing {
    pub fn svg(&self) -> String {
        let mut out = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" font-family="Arial, PingFang SC, Noto Sans CJK SC, Microsoft YaHei, sans-serif" font-size="12">
<rect width="100%" height="100%" fill="#f7f9fa"/>"##,
            self.width.ceil(),
            self.height.ceil()
        );
        for link in &self.edges {
            let [(x, y), (a, _), (b, _), (u, v)] = link.points;
            let sign = if b > u { 1. } else { -1. };
            let _ = writeln!(
                out,
                r##"<path d="M{x} {y} C{a} {y} {b} {v} {u} {v} M{} {} L{u} {v} L{} {}" stroke="#39998e" stroke-width="1.8" fill="none"/><circle cx="{x}" cy="{y}" r="3" fill="#319386"/>"##,
                u + sign * 6.,
                v - 4.,
                u + sign * 6.,
                v + 4.
            );
        }
        for n in &self.nodes {
            let _ = writeln!(
                out,
                r##"<g transform="translate({} {})"><rect width="{WIDTH}" height="{}" fill="white" stroke="#c5d4d9" rx="7"/><path d="M0 7 Q0 0 7 0 H235 Q242 0 242 7 V{HEADER} H0 Z" fill="#e1f2ef"/><text x="12" y="23" font-size="14" fill="#135751" font-weight="bold">{}</text><text x="230" y="22" fill="#3f6e6b" text-anchor="end">{}</text>"##,
                n.x,
                n.y,
                n.height,
                short(&n.title, 22),
                html(&n.tag)
            );
            for (j, line) in n.rows.iter().enumerate() {
                let y = HEADER + ROW * j as f32 + 16.;
                let _ = writeln!(
                    out,
                    r##"<text x="10" y="{y}" font-size="10" fill="#13796e">{}</text><text x="34" y="{y}" fill="#1d3442">{}</text><text x="231" y="{y}" text-anchor="end" fill="#637786" font-size="11">{}</text>"##,
                    line.key,
                    short(&line.name, if line.label.is_empty() { 28 } else { 16 }),
                    short(&line.label, 13)
                );
            }
            out.push_str("</g>\n")
        }
        out.push_str("</svg>");
        out
    }
}

/// Only called with graphics produced by Tabula, never raw external SVG.
pub fn render_graphic(kind: FileKind, svg: String) -> Result<Vec<u8>> {
    if matches!(kind, FileKind::Svg) {
        return Ok(svg.into_bytes());
    }
    let mut options = svg2pdf::usvg::Options::default();
    options.fontdb_mut().load_system_fonts();
    let tree = svg2pdf::usvg::Tree::from_str(&svg, &options)?;
    match kind {
        FileKind::Pdf => svg2pdf::to_pdf(&tree, Default::default(), Default::default())
            .map_err(|e| anyhow::anyhow!("PDF 导出失败 · {e:?}")),
        FileKind::Png => {
            let size = tree.size();
            let scale = (12_000. / size.width().max(size.height())).min(2.0);
            let (w, h) = (
                (size.width() * scale).ceil() as u32,
                (size.height() * scale).ceil() as u32,
            );
            ensure!(
                u64::from(w) * u64::from(h) <= 48_000_000,
                "位图过大，请导出 SVG 或 PDF"
            );
            let mut image = resvg::tiny_skia::Pixmap::new(w, h).context("无法分配位图")?;
            resvg::render(
                &tree,
                resvg::tiny_skia::Transform::from_scale(scale, scale),
                &mut image.as_mut(),
            );
            Ok(image.encode_png()?)
        }
        _ => unreachable!(),
    }
}
