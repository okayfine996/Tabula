use std::fmt::Write;

use super::*;
use crate::{
    i18n::{tf, tr},
    studio::{graphics::print_graphics, html},
};

pub const WIDTH: f32 = 242.;
pub const HEADER: f32 = 36.;
pub const ROW: f32 = 24.;
pub const MAX_LABEL_ROWS: usize = 40;

pub struct Drawing {
    pub width: f32,
    pub height: f32,
    pub notation: Notation,
    pub routing: Routing,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub notes: Vec<DiagramNote>,
}
pub struct Node {
    pub id: usize,
    pub x: f32,
    pub y: f32,
    pub height: f32,
    pub title: String,
    pub tag: String,
    pub color: Option<String>,
    pub rows: Vec<Line>,
}
pub struct Line {
    pub column: Option<usize>,
    pub name: String,
    pub label: String,
    pub key: &'static str,
}
pub struct Edge {
    pub from: usize,
    pub to: usize,
    pub points: [(f32, f32); 4],
    pub identifying: bool,
    pub nullable: bool,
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
    fn anchor(&self, col: &str, level: Level, y: f32) -> f32 {
        if level == Level::Conceptual {
            return y + HEADER * 0.5;
        }
        let i = self
            .table
            .columns
            .iter()
            .position(|c| c.name == col)
            .unwrap_or(0)
            .min(MAX_LABEL_ROWS);
        y + HEADER + ROW * (i as f32 + 0.5)
    }
}
fn logical(c: &TableColumn) -> &'static str {
    let ty = c.data_type.to_ascii_lowercase();
    let ty = ty.split(['(', ' ']).next().unwrap_or_default();
    match ty {
        "bigint" | "integer" | "int" | "smallint" | "int2" | "int4" | "int8" | "serial"
        | "tinyint" => tr("整数"),
        "real" | "float" | "double" | "decimal" | "numeric" | "float4" | "float8" => tr("数值"),
        "timestamp" | "time" | "datetime" | "date" | "datetime2" => tr("时间"),
        "boolean" | "bool" | "bit" => tr("布尔"),
        "blob" | "bytea" | "binary" | "varbinary" => tr("二进制"),
        "json" | "jsonb" => "JSON",
        _ => tr("文本"),
    }
}

fn layout_positions(entities: &[&Entity], level: Level) -> BTreeMap<String, Position> {
    // Place referenced tables first. Cycles share a rank. Split long
    // ranks into several stacks to avoid one very tall canvas.
    let indexes = entities
        .iter()
        .enumerate()
        .map(|(i, e)| (e.table.name.as_str(), i))
        .collect::<BTreeMap<_, _>>();
    let mut deps = entities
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
    let mut pending = (0..entities.len()).collect::<BTreeSet<_>>();
    let mut stacks = Vec::new();
    let max_height = (entities.len() as f32).sqrt().ceil().max(3.) as usize;
    while !pending.is_empty() {
        let mut batch = pending
            .iter()
            .copied()
            .filter(|&i| deps.get(i).is_none_or(BTreeSet::is_empty))
            .collect::<Vec<_>>();
        if batch.is_empty() {
            let Some(&i) = pending
                .iter()
                .min_by_key(|&&j| deps.get(j).map_or(0, BTreeSet::len))
            else {
                break;
            };
            batch.push(i);
        }
        for &i in &batch {
            pending.remove(&i);
        }
        for &k in &pending {
            if let Some(set) = deps.get_mut(k) {
                set.retain(|i| pending.contains(i));
            }
        }
        for stack in batch.chunks(max_height) {
            stacks.push(stack.to_vec())
        }
    }
    let mut positions = BTreeMap::new();
    for (j, s) in stacks.into_iter().enumerate() {
        let mut y = 24.;
        for i in s {
            if let Some(e) = entities.get(i) {
                positions.insert(
                    e.table.name.clone(),
                    Position {
                        x: 24. + j as f32 * (WIDTH + 82.),
                        y,
                    },
                );
                y += e.height(level) + 38.;
            }
        }
    }

    positions
}

impl Document {
    pub fn layout(&mut self) {
        let positions = layout_positions(&self.entities.iter().collect::<Vec<_>>(), self.level);
        for e in &mut self.entities {
            if let Some(pos) = positions.get(&e.table.name) {
                e.x = pos.x;
                e.y = pos.y;
            }
        }
    }

    pub(super) fn page_layout(&self, page: &DiagramPage) -> BTreeMap<String, Position> {
        let names = page.entities.iter().collect::<BTreeSet<_>>();
        let entities = self
            .entities
            .iter()
            .filter(|e| names.contains(&e.table.name))
            .collect::<Vec<_>>();
        layout_positions(&entities, self.level)
    }
    /// Export the model overview followed by its named diagrams in model order.
    pub fn print_diagrams(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let count = self.pages.len().saturating_add(1);
        let sheets = std::iter::once(None)
            .chain(self.pages.iter().map(Some))
            .enumerate()
            .map(|(i, page)| {
                let header = page.map_or_else(
                    || self.name.clone(),
                    |p| format!("{} / {}", self.name, p.name),
                );
                self.diagram(page)
                    .render_svg(Some((&header, i.saturating_add(1), count)))
            });
        print_graphics(sheets, 65)
    }

    pub fn drawing(&self) -> Drawing {
        self.diagram(None)
    }

    /// Node and edge identifiers always index the source model. Filtering out
    /// the first table must not redirect a drag or an edit to the wrong table.
    pub fn diagram(&self, page: Option<&DiagramPage>) -> Drawing {
        let visible = page.map(|p| p.entities.iter().collect::<BTreeSet<_>>());
        let position = |e: &Entity| {
            page.and_then(|p| p.positions.get(&e.table.name))
                .copied()
                .unwrap_or(Position { x: e.x, y: e.y })
        };
        let mut drawing = Drawing {
            width: 256.,
            height: 120.,
            notation: self.notation,
            routing: self.routing,
            nodes: vec![],
            edges: vec![],
            notes: page.map_or_else(|| self.notes.clone(), |p| p.notes.clone()),
        };
        let names = self
            .entities
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                visible
                    .as_ref()
                    .is_none_or(|names| names.contains(&e.table.name))
            })
            .map(|(i, e)| (e.table.name.as_str(), i))
            .collect::<BTreeMap<_, _>>();
        for (i, e) in self.entities.iter().enumerate() {
            let t = &e.table;
            if !names.contains_key(t.name.as_str()) {
                continue;
            }
            let here = position(e);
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
                let Some(parent) = self.entities.get(other) else {
                    continue;
                };
                let there = position(parent);
                let y = e.anchor(&fk.column, self.level, here.y);
                let mut by = parent.anchor(&fk.referenced_column, self.level, there.y);
                let same = (here.x - there.x).abs() < WIDTH + 12.;
                let left = here.x > there.x;
                let x = if !same && left {
                    here.x
                } else {
                    here.x + WIDTH
                };
                let bx = if same || left {
                    there.x + WIDTH
                } else {
                    there.x
                };
                let (a, b) = if same {
                    let d = x.max(bx) + if i == other { 55. } else { 34. };
                    if y == by {
                        by += 14.
                    }
                    (d, d)
                } else if self.routing == Routing::Orthogonal {
                    let mid = (x + bx) * 0.5;
                    (mid, mid)
                } else {
                    (x + (bx - x) * 0.52, bx - (bx - x) * 0.52)
                };
                let fk_col = t.columns.iter().find(|c| c.name == fk.column);
                let identifying = fk_col.is_some_and(|c| c.primary_key);
                let nullable = fk_col.is_some_and(|c| c.nullable && !c.primary_key);
                drawing.width = drawing.width.max(a.max(b) + 24.);
                drawing.edges.push(Edge {
                    from: i,
                    to: other,
                    points: [(x, y), (a, y), (b, by), (bx, by)],
                    identifying,
                    nullable,
                });
            }
            if self.level == Level::Conceptual {
                if !e.note.is_empty() {
                    rows.push(Line {
                        column: None,
                        name: e.note.clone(),
                        label: String::new(),
                        key: "",
                    })
                }
            } else {
                for (index, c) in t.columns.iter().take(MAX_LABEL_ROWS).enumerate() {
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
                        column: Some(index),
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
                        column: None,
                        name: tf!(
                            "还有 {} 个字段",
                            "More columns: {}",
                            t.columns.len() - MAX_LABEL_ROWS
                        ),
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
                x: here.x,
                y: here.y,
                height,
                title,
                tag,
                color: e.color.clone(),
                rows,
            });
            drawing.width = drawing.width.max(here.x + WIDTH + 24.);
            drawing.height = drawing.height.max(here.y + height + 24.);
        }
        for note in &drawing.notes {
            drawing.width = drawing.width.max(note.x + note.width + 24.);
            drawing.height = drawing.height.max(note.y + note.height + 24.);
        }
        drawing
    }
}
/// Body text is wrapped before XML escaping so entities consume one cell.
/// Newlines in a memo are meaningful even when a line is blank.
fn annotation_lines(note: &DiagramNote) -> Vec<String> {
    let limit = ((note.width - 20.) / 6.4).floor().max(2.) as usize;
    let rows = ((note.height - 29.) / 15.).floor().max(0.) as usize;
    if rows == 0 {
        return Vec::new();
    }
    let mut result = Vec::new();
    for paragraph in note.body.split('\n') {
        let mut current = String::new();
        let mut used = 0usize;
        for word in paragraph.split_whitespace() {
            let cells = word
                .chars()
                .map(|c| if c.is_ascii() { 1usize } else { 2 })
                .sum::<usize>();
            if used > 0 && used + 1 + cells > limit {
                result.push(std::mem::take(&mut current));
                used = 0;
            }
            if used > 0 {
                current.push(' ');
                used += 1;
            }
            for ch in word.chars() {
                let cells = if ch.is_ascii() { 1 } else { 2 };
                if used + cells > limit {
                    result.push(std::mem::take(&mut current));
                    used = 0;
                }
                current.push(ch);
                used += cells;
            }
        }
        result.push(current);
        if result.len() > rows {
            break;
        }
    }
    if result.len() > rows {
        result.truncate(rows);
        if let Some(last) = result.last_mut() {
            last.pop();
            last.push('…');
        }
    }
    result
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
/// Control points of the first half of a cubic curve, without its start.
pub(crate) fn first_half(p: [(f32, f32); 4]) -> [(f32, f32); 3] {
    let mid = |a: (f32, f32), b: (f32, f32)| (f32::midpoint(a.0, b.0), f32::midpoint(a.1, b.1));
    let (ab, bc, cd) = (mid(p[0], p[1]), mid(p[1], p[2]), mid(p[2], p[3]));
    let abc = mid(ab, bc);
    [ab, abc, mid(abc, mid(bc, cd))]
}

impl Drawing {
    pub fn svg(&self) -> String {
        self.render_svg(None)
    }
    fn render_svg(&self, heading: Option<(&str, usize, usize)>) -> String {
        let scale = self.width.max(self.height).max(400.) / 640.;
        let offset = if heading.is_some() { 40. * scale } else { 0. };
        let width = self
            .width
            .max(if heading.is_some() { 560. * scale } else { 0. });
        let mut out = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" font-family="Arial, PingFang SC, Noto Sans CJK SC, Microsoft YaHei, sans-serif" font-size="12">
<rect width="100%" height="100%" fill="#f7f9fa"/>"##,
            width.ceil(),
            (self.height + offset).ceil()
        );
        if let Some((title, index, count)) = heading {
            let _ = writeln!(
                out,
                r##"<g transform="scale({scale})"><text x="12" y="24" font-size="15" font-weight="bold" fill="#135751">{}</text><text x="{}" y="24" text-anchor="end" fill="#3f6e6b">{index} / {count}</text></g><g transform="translate(0 {offset})">"##,
                short(title, 54),
                width / scale - 12.
            );
        }
        for link in &self.edges {
            let [(x, y), (a, _), (b, _), (u, v)] = link.points;
            let sign_child = if a > x { 1. } else { -1. };
            let sign_parent = if b > u { 1. } else { -1. };
            let dash = if matches!(self.notation, Notation::Idef1x) && !link.identifying
                || self.notation == Notation::Barker
            {
                r#" stroke-dasharray="5,4""#
            } else {
                ""
            };
            let line = match self.routing {
                Routing::Orthogonal => format!("M{x} {y} H{a} V{v} H{u}"),
                Routing::Curved => format!("M{x} {y} C{a} {y} {b} {v} {u} {v}"),
            };
            let _ = writeln!(
                out,
                r##"<path d="{line}" stroke="#39998e" stroke-width="1.8" fill="none"{dash}/>"##
            );
            match self.notation {
                Notation::CrowsFoot => {
                    // Child side: crow's foot fan + optional circle or mandatory bar.
                    let cx = x + sign_child * 12.;
                    let _ = writeln!(
                        out,
                        r##"<path d="M{cx} {y} L{x} {} M{cx} {y} L{x} {y} M{cx} {y} L{x} {}" stroke="#39998e" stroke-width="1.6" fill="none"/>"##,
                        y - 5.,
                        y + 5.
                    );
                    if link.nullable {
                        let _ = writeln!(
                            out,
                            r##"<circle cx="{}" cy="{y}" r="3.5" fill="#f7f9fa" stroke="#39998e" stroke-width="1.5"/>"##,
                            x + sign_child * 18.
                        );
                    } else {
                        let bar_x = x + sign_child * 16.;
                        let _ = writeln!(
                            out,
                            r##"<line x1="{bar_x}" y1="{}" x2="{bar_x}" y2="{}" stroke="#39998e" stroke-width="1.6"/>"##,
                            y - 5.,
                            y + 5.
                        );
                    }
                    // Parent side: double bar (exactly one).
                    let b1 = u + sign_parent * 6.;
                    let b2 = u + sign_parent * 11.;
                    let _ = writeln!(
                        out,
                        r##"<line x1="{b1}" y1="{}" x2="{b1}" y2="{}" stroke="#39998e" stroke-width="1.6"/><line x1="{b2}" y1="{}" x2="{b2}" y2="{}" stroke="#39998e" stroke-width="1.6"/>"##,
                        v - 5.,
                        v + 5.,
                        v - 5.,
                        v + 5.
                    );
                }
                Notation::Idef1x => {
                    let _ = writeln!(
                        out,
                        r##"<circle cx="{}" cy="{y}" r="3.8" fill="#319386"/>"##,
                        x + sign_child * 5.
                    );
                }
                Notation::Barker => {
                    // Dashed means optional. The parent may have no children, so its half always
                    // is, and the child's half is solid when it needs a parent.
                    let fan = x + sign_child * 12.;
                    let _ = writeln!(
                        out,
                        r##"<path d="M{fan} {y} L{x} {} M{fan} {y} L{x} {y} M{fan} {y} L{x} {}" stroke="#39998e" stroke-width="1.6" fill="none"/>"##,
                        y - 5.,
                        y + 5.
                    );
                    if !link.nullable {
                        let half = match self.routing {
                            Routing::Orthogonal => {
                                format!("M{x} {y} H{a} V{}", f32::midpoint(y, v))
                            }
                            Routing::Curved => {
                                let [p, q, r] = first_half([(x, y), (a, y), (b, v), (u, v)]);
                                format!("M{x} {y} C{} {} {} {} {} {}", p.0, p.1, q.0, q.1, r.0, r.1)
                            }
                        };
                        let _ = writeln!(
                            out,
                            r##"<path d="{half}" stroke="#39998e" stroke-width="1.8" fill="none"/>"##
                        );
                    }
                    if link.identifying {
                        let bar = x + sign_child * 16.;
                        let _ = writeln!(
                            out,
                            r##"<path d="M{bar} {} V{}" stroke="#39998e" stroke-width="1.6"/>"##,
                            y - 5.,
                            y + 5.
                        );
                    }
                }
                Notation::Uml => {
                    let card = if link.nullable { "0..*" } else { "1..*" };
                    let _ = writeln!(
                        out,
                        r##"<text x="{}" y="{}" font-size="10" fill="#135751">{card}</text><text x="{}" y="{}" font-size="10" fill="#135751">1</text>"##,
                        x + sign_child * 8.,
                        y - 5.,
                        u + sign_parent * 8.,
                        v - 5.
                    );
                }
                Notation::Simple => {
                    let _ = writeln!(
                        out,
                        r##"<path d="M{} {} L{u} {v} L{} {}" stroke="#39998e" stroke-width="1.8" fill="none"/><circle cx="{x}" cy="{y}" r="3" fill="#319386"/>"##,
                        u + sign_parent * 6.,
                        v - 4.,
                        u + sign_parent * 6.,
                        v + 4.
                    );
                }
            }
        }
        for n in &self.nodes {
            let header_fill = n.color.as_deref().unwrap_or("#e1f2ef");
            let stroke = n.color.as_deref().unwrap_or("#c5d4d9");
            let _ = writeln!(
                out,
                r##"<g transform="translate({} {})"><rect width="{WIDTH}" height="{}" fill="white" stroke="{stroke}" rx="7"/><path d="M0 7 Q0 0 7 0 H235 Q242 0 242 7 V{HEADER} H0 Z" fill="{header_fill}"/><text x="12" y="23" font-size="14" fill="#135751" font-weight="bold">{}</text><text x="230" y="22" fill="#3f6e6b" text-anchor="end">{}</text>"##,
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
        for note in &self.notes {
            let fill = note
                .color
                .as_deref()
                .filter(|s| valid_hex_color(s))
                .unwrap_or("#fff8dc");
            let _ = writeln!(
                out,
                r##"<g transform="translate({} {})"><rect width="{}" height="{}" rx="6" fill="{fill}" stroke="#adb9b6"/><text x="10" y="20" font-size="12" font-weight="bold" fill="#243d3c">{}</text>"##,
                note.x,
                note.y,
                note.width,
                note.height,
                short(&note.title, ((note.width - 20.) / 7.) as usize)
            );
            for (i, text) in annotation_lines(note).iter().enumerate() {
                let y = 40 + i * 15;
                let _ = writeln!(
                    out,
                    r##"<text x="10" y="{y}" font-size="11" fill="#324953">{}</text>"##,
                    html(text)
                );
            }
            out.push_str("</g>\n");
        }
        if heading.is_some() {
            out.push_str("</g>");
        }
        out.push_str("</svg>");
        out
    }
}
