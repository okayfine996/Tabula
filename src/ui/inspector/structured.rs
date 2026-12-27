//! Structured read-only cell viewers for XML trees, safe HTML text extraction,
//! and WKT / GeoJSON vector geometry rendered onto a GPUI canvas.
use gpui_kit::{
    Div, HighlightStyle, Hsla, ParentElement as _, PathBuilder, Rgba, Styled as _, StyledText,
    base::StyledExt as _, canvas, div, point, prelude::FluentBuilder as _, px, relative,
};
use roxmltree::{Document, Node};
use serde_json::Value;

use super::{accent, column, hairline, info, ink, line, mono_font, muted, paper, row};
use crate::i18n::{tf, tr};

const MAX_XML_BYTES: usize = 256 * 1024;
const MAX_XML_NODES: usize = 1000;
const MAX_XML_ATTRIBUTES: usize = 16;
const MAX_XML_TEXT: usize = 200;
/// Deeper elements stay at this level, so that their text keeps room in a narrow panel.
const MAX_XML_INDENT: usize = 9;
const MAX_HTML_BLOCKS: usize = 500;
const MAX_GEOM_VERTICES: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct XmlNodeLine {
    pub depth: usize,
    /// The name of an element with its prefix. Text between elements has none.
    pub tag: Option<String>,
    pub attrs: Vec<(String, String)>,
    pub text: Option<String>,
}

/// Detect whether `raw` looks like an XML document/fragment (non-HTML).
pub(super) fn looks_like_xml(raw: &str) -> bool {
    let trimmed = raw.trim_start();
    trimmed.starts_with("<?xml")
        || (trimmed.starts_with('<')
            && trimmed.ends_with('>')
            && !looks_like_html(trimmed)
            && !trimmed.starts_with("<!--"))
}

/// The text without the space around it, cut to a length that a line can hold.
fn shorten(text: &str) -> Option<String> {
    let text = text.trim();
    let mut short: String = text.chars().take(MAX_XML_TEXT).collect();
    if short.len() < text.len() {
        short.push('…');
    }
    (!short.is_empty()).then_some(short)
}

/// The name of an element as the document writes it, with its prefix.
fn written_name(node: Node<'_, '_>) -> String {
    node.document()
        .input_text()
        .get(node.range())
        .and_then(|source| source.strip_prefix('<'))
        .and_then(|source| {
            source
                .split(|c: char| c.is_whitespace() || matches!(c, '/' | '>'))
                .next()
        })
        .unwrap_or(node.tag_name().name())
        .to_owned()
}

/// The namespaces that an element adds to those of its parent, as attributes.
fn declared_namespaces<'a>(node: Node<'a, 'a>) -> impl Iterator<Item = (String, String)> + 'a {
    node.namespaces()
        .filter(move |space| {
            space.name() != Some("xml")
                && !node
                    .parent_element()
                    .is_some_and(|parent| parent.namespaces().any(|known| known == *space))
        })
        .map(|space| {
            let name = space
                .name()
                .map_or_else(|| "xmlns".to_owned(), |name| format!("xmlns:{name}"));
            (name, space.uri().to_owned())
        })
}

/// Parse bounded XML into indented display lines.
pub(super) fn parse_xml_tree(raw: &str) -> Option<(Vec<XmlNodeLine>, bool)> {
    if raw.len() > MAX_XML_BYTES {
        return None;
    }
    let doc = Document::parse(raw).ok()?;
    let mut out = Vec::new();
    let mut truncated = false;
    fn walk(node: Node<'_, '_>, depth: usize, out: &mut Vec<XmlNodeLine>, truncated: &mut bool) {
        let loose_text = node.is_text() && depth > 0;
        if !node.is_element() && !loose_text {
            return;
        }
        let text = shorten(node.text().unwrap_or(""));
        if loose_text && text.is_none() {
            return;
        }
        if out.len() >= MAX_XML_NODES {
            *truncated = true;
            return;
        }
        if loose_text {
            out.push(XmlNodeLine {
                depth,
                tag: None,
                attrs: Vec::new(),
                text,
            });
            return;
        }
        let has_element_child = node.children().any(|c| c.is_element());
        out.push(XmlNodeLine {
            depth,
            tag: Some(written_name(node)),
            attrs: declared_namespaces(node)
                .chain(node.attributes().map(|a| {
                    let name = node.document().input_text().get(a.range_qname());
                    (name.unwrap_or(a.name()).to_owned(), a.value().to_owned())
                }))
                .take(MAX_XML_ATTRIBUTES)
                .collect(),
            text: if has_element_child { None } else { text },
        });
        if !has_element_child {
            return;
        }
        for child in node.children() {
            walk(child, depth + 1, out, truncated);
        }
    }
    walk(doc.root_element(), 0, &mut out, &mut truncated);
    Some((out, truncated))
}

/// The parts of a line of XML that have a color of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum XmlPart {
    Tag,
    Name,
    Value,
    Text,
}

/// Writes the elements as indented lines of XML, with an end tag after the last child.
fn xml_lines(nodes: &[XmlNodeLine]) -> Vec<(usize, Vec<(XmlPart, String)>)> {
    let mut lines = Vec::with_capacity(nodes.len() * 2);
    let mut open: Vec<(usize, &str)> = Vec::new();
    for (index, node) in nodes.iter().enumerate() {
        while let Some(parent) = open.pop_if(|(depth, _)| *depth >= node.depth) {
            lines.push((parent.0, vec![end_tag(parent.1)]));
        }
        let Some(tag) = node.tag.as_deref() else {
            let text = node.text.clone().unwrap_or_default();
            lines.push((node.depth, vec![(XmlPart::Text, text)]));
            continue;
        };
        let mut parts = vec![(XmlPart::Tag, format!("<{tag}"))];
        for (name, value) in &node.attrs {
            parts.push((XmlPart::Name, format!(" {name}=")));
            parts.push((XmlPart::Value, format!("\"{value}\"")));
        }
        if let Some(text) = &node.text {
            parts.push((XmlPart::Tag, ">".into()));
            parts.push((XmlPart::Text, text.clone()));
            parts.push(end_tag(tag));
        } else if nodes
            .get(index + 1)
            .is_some_and(|next| next.depth > node.depth)
        {
            parts.push((XmlPart::Tag, ">".into()));
            open.push((node.depth, tag));
        } else {
            parts.push((XmlPart::Tag, "/>".into()));
        }
        lines.push((node.depth, parts));
    }
    while let Some((depth, tag)) = open.pop() {
        lines.push((depth, vec![end_tag(tag)]));
    }
    lines
}

fn end_tag(tag: &str) -> (XmlPart, String) {
    (XmlPart::Tag, format!("</{tag}>"))
}

/// Render parsed XML lines with syntax-colored tags and attributes.
pub(super) fn render_xml_tree(nodes: &[XmlNodeLine], truncated: bool) -> Div {
    let mut body = column().w_full().font_family(mono_font());
    for (depth, parts) in xml_lines(nodes) {
        let mut text = String::new();
        let mut colors = Vec::with_capacity(parts.len());
        for (part, piece) in parts {
            let start = text.len();
            text.push_str(&piece);
            let color: Hsla = match part {
                XmlPart::Tag => info().into(),
                XmlPart::Name => muted().into(),
                XmlPart::Value => accent().into(),
                XmlPart::Text => ink().into(),
            };
            colors.push((start..text.len(), HighlightStyle::color(color)));
        }
        body = body.child(
            div()
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .pl(px(depth.min(MAX_XML_INDENT) as f32 * 14.))
                .text_size(px(12.))
                .line_height(relative(1.6))
                .child(StyledText::new(text).with_highlights(colors)),
        );
    }
    body.when(truncated, |b| {
        b.child(
            div()
                .text_xs()
                .text_color(muted())
                .child(tr("（节点过多，已截断前 1000 个节点）")),
        )
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum HtmlBlock {
    Heading(String),
    Paragraph(String),
    Item(String),
}

/// Where the text of a page being read belongs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HtmlPlace {
    Heading,
    Paragraph,
    Item,
}

impl HtmlPlace {
    fn block(self, text: String) -> HtmlBlock {
        match self {
            Self::Heading => HtmlBlock::Heading(text),
            Self::Paragraph => HtmlBlock::Paragraph(text),
            Self::Item => HtmlBlock::Item(text),
        }
    }
}

/// Detect common HTML documents or fragments.
pub(super) fn looks_like_html(raw: &str) -> bool {
    let prefix = raw
        .trim_start()
        .chars()
        .take(64)
        .collect::<String>()
        .to_ascii_lowercase();
    prefix.starts_with("<!doctype html")
        || prefix.starts_with("<html")
        || prefix.starts_with("<body")
        || prefix.starts_with("<div")
        || prefix.starts_with("<section")
        || prefix.starts_with("<article")
        || prefix.starts_with("<table")
        || prefix.starts_with("<p>")
        || prefix.starts_with("<p ")
        || (1..=6).any(|n| prefix.starts_with(&format!("<h{n}")))
}

/// Safely extract readable text blocks from HTML while stripping `<script>` and `<style>`.
pub(super) fn extract_html_preview(raw: &str) -> Vec<HtmlBlock> {
    let mut cleaned = String::with_capacity(raw.len().min(MAX_XML_BYTES));
    let src = &raw[..raw.floor_char_boundary(raw.len().min(MAX_XML_BYTES))];
    let lower = src.to_ascii_lowercase();
    let mut pos = 0usize;
    while pos < src.len() {
        let next_script = lower[pos..].find("<script").map(|i| pos + i);
        let next_style = lower[pos..].find("<style").map(|i| pos + i);
        let next = match (next_script, next_style) {
            (Some(a), Some(b)) => Some((a.min(b), a <= b)),
            (Some(a), None) => Some((a, true)),
            (None, Some(b)) => Some((b, false)),
            (None, None) => None,
        };
        let Some((start, is_script)) = next else {
            cleaned.push_str(&src[pos..]);
            break;
        };
        cleaned.push_str(&src[pos..start]);
        let end_tag = if is_script { "</script>" } else { "</style>" };
        if let Some(rel_end) = lower[start..].find(end_tag) {
            pos = start + rel_end + end_tag.len();
        } else {
            break;
        }
    }

    let mut blocks = Vec::new();
    let mut current = String::new();
    let mut in_tag = false;
    let mut tag_buf = String::new();
    let mut place = HtmlPlace::Paragraph;
    for ch in cleaned.chars() {
        if blocks.len() >= MAX_HTML_BLOCKS {
            break;
        }
        if ch == '<' {
            in_tag = true;
            tag_buf.clear();
            continue;
        }
        if in_tag {
            if ch == '>' {
                in_tag = false;
                let tag = tag_buf
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let flush = matches!(
                    tag.as_str(),
                    "p" | "/p"
                        | "div"
                        | "/div"
                        | "br"
                        | "br/"
                        | "li"
                        | "/li"
                        | "tr"
                        | "/tr"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                        | "/h1"
                        | "/h2"
                        | "/h3"
                        | "/h4"
                        | "/h5"
                        | "/h6"
                );
                if flush {
                    let text = decode_basic_entities(current.trim());
                    let empty = text.is_empty();
                    if !empty {
                        blocks.push(place.block(text));
                    }
                    current.clear();
                    place = match tag.as_str() {
                        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => HtmlPlace::Heading,
                        "li" => HtmlPlace::Item,
                        // A paragraph that opens an item is the text of the item.
                        "p" | "div" if empty && place == HtmlPlace::Item => HtmlPlace::Item,
                        _ => HtmlPlace::Paragraph,
                    };
                }
            } else {
                tag_buf.push(ch);
            }
            continue;
        }
        if ch.is_whitespace() {
            if !current.ends_with(' ') && !current.is_empty() {
                current.push(' ');
            }
        } else {
            current.push(ch);
        }
    }
    let tail = decode_basic_entities(current.trim());
    if !tail.is_empty() && blocks.len() < MAX_HTML_BLOCKS {
        blocks.push(place.block(tail));
    }
    blocks
}

fn decode_basic_entities(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// Render extracted HTML blocks without executing scripts or remote resources.
pub(super) fn render_html_preview(blocks: &[HtmlBlock]) -> Div {
    let mut body = column().w_full().gap_2();
    if blocks.is_empty() {
        return body.child(
            div()
                .text_xs()
                .text_color(muted())
                .child(tr("（无可见 HTML 文本内容）")),
        );
    }
    for block in blocks {
        match block {
            HtmlBlock::Heading(text) => {
                body = body.child(
                    div()
                        .text_size(px(14.))
                        .font_semibold()
                        .text_color(ink())
                        .child(text.clone()),
                );
            }
            HtmlBlock::Paragraph(text) => {
                body = body.child(
                    div()
                        .text_size(px(12.))
                        .line_height(relative(1.5))
                        .text_color(ink())
                        .child(text.clone()),
                );
            }
            HtmlBlock::Item(text) => {
                body = body.child(
                    div()
                        .flex()
                        .gap_2()
                        .pl_1()
                        .text_size(px(12.))
                        .line_height(relative(1.5))
                        .text_color(ink())
                        .child(div().flex_shrink_0().text_color(muted()).child("•"))
                        .child(div().flex_1().min_w_0().child(text.clone())),
                );
            }
        }
    }
    body
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct GeometryScene {
    pub kind_label: String,
    pub bbox: (f64, f64, f64, f64),
    pub points: Vec<(f64, f64)>,
    pub polylines: Vec<Vec<(f64, f64)>>,
    pub polygons: Vec<Vec<(f64, f64)>>,
}

impl GeometryScene {
    fn new(kind_label: impl Into<String>) -> Self {
        Self {
            kind_label: kind_label.into(),
            bbox: (
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ),
            points: Vec::new(),
            polylines: Vec::new(),
            polygons: Vec::new(),
        }
    }

    fn vertex_count(&self) -> usize {
        self.points.len()
            + self.polylines.iter().map(Vec::len).sum::<usize>()
            + self.polygons.iter().map(Vec::len).sum::<usize>()
    }

    fn expand(&mut self, (x, y): (f64, f64)) {
        if x.is_finite() && y.is_finite() {
            self.bbox.0 = self.bbox.0.min(x);
            self.bbox.1 = self.bbox.1.min(y);
            self.bbox.2 = self.bbox.2.max(x);
            self.bbox.3 = self.bbox.3.max(y);
        }
    }

    fn finalize(self) -> Option<Self> {
        (self.vertex_count() > 0 && self.bbox.0.is_finite() && self.bbox.1.is_finite())
            .then_some(self)
    }
}

/// Parse WKT (`POINT`, `LINESTRING`, `POLYGON`, `MULTI*`, optional `SRID=...;`)
/// or GeoJSON (`Point`, `LineString`, `Polygon`, `Multi*`, `Feature`, `FeatureCollection`).
pub(super) fn parse_geometry(raw: &str) -> Option<GeometryScene> {
    if raw.len() > MAX_XML_BYTES {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        let json: Value = serde_json::from_str(trimmed).ok()?;
        let mut scene = GeometryScene::new(
            json.get("type")
                .and_then(Value::as_str)
                .unwrap_or("GeoJSON"),
        );
        parse_geojson_value(&json, &mut scene)?;
        return scene.finalize();
    }
    let body = if let Some(rest) = trimmed
        .strip_prefix("SRID=")
        .or_else(|| trimmed.strip_prefix("srid="))
    {
        rest.split_once(';')?.1.trim()
    } else {
        trimmed
    };
    parse_wkt(body)
}

fn parse_geojson_value(val: &Value, scene: &mut GeometryScene) -> Option<()> {
    let ty = val.get("type")?.as_str()?;
    match ty {
        "FeatureCollection" => {
            for f in val.get("features")?.as_array()? {
                let _ = parse_geojson_value(f, scene);
            }
        }
        "Feature" => {
            if let Some(geom) = val.get("geometry")
                && !geom.is_null()
            {
                parse_geojson_value(geom, scene)?;
            }
        }
        "GeometryCollection" => {
            for g in val.get("geometries")?.as_array()? {
                parse_geojson_value(g, scene)?;
            }
        }
        "Point" => {
            let pt = coord_pair(val.get("coordinates")?)?;
            push_point(scene, pt);
        }
        "MultiPoint" => {
            for item in val.get("coordinates")?.as_array()? {
                if let Some(pt) = coord_pair(item) {
                    push_point(scene, pt);
                }
            }
        }
        "LineString" => {
            let pts = coord_seq(val.get("coordinates")?)?;
            push_line(scene, pts);
        }
        "MultiLineString" => {
            for item in val.get("coordinates")?.as_array()? {
                if let Some(pts) = coord_seq(item) {
                    push_line(scene, pts);
                }
            }
        }
        "Polygon" => {
            if let Some(outer) = val.get("coordinates")?.as_array()?.first()
                && let Some(pts) = coord_seq(outer)
            {
                push_polygon(scene, pts);
            }
        }
        "MultiPolygon" => {
            for poly in val.get("coordinates")?.as_array()? {
                if let Some(outer) = poly.as_array().and_then(|rings| rings.first())
                    && let Some(pts) = coord_seq(outer)
                {
                    push_polygon(scene, pts);
                }
            }
        }
        _ => return None,
    }
    Some(())
}

fn coord_pair(val: &Value) -> Option<(f64, f64)> {
    let arr = val.as_array()?;
    let x = arr.first()?.as_f64()?;
    let y = arr.get(1)?.as_f64()?;
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

fn coord_seq(val: &Value) -> Option<Vec<(f64, f64)>> {
    let arr = val.as_array()?;
    let mut pts = Vec::with_capacity(arr.len().min(MAX_GEOM_VERTICES));
    for item in arr.iter().take(MAX_GEOM_VERTICES) {
        pts.push(coord_pair(item)?);
    }
    (!pts.is_empty()).then_some(pts)
}

fn push_point(scene: &mut GeometryScene, pt: (f64, f64)) {
    if scene.vertex_count() < MAX_GEOM_VERTICES {
        scene.expand(pt);
        scene.points.push(pt);
    }
}

fn push_line(scene: &mut GeometryScene, pts: Vec<(f64, f64)>) {
    if scene.vertex_count() + pts.len() <= MAX_GEOM_VERTICES {
        for &p in &pts {
            scene.expand(p);
        }
        scene.polylines.push(pts);
    }
}

fn push_polygon(scene: &mut GeometryScene, pts: Vec<(f64, f64)>) {
    if scene.vertex_count() + pts.len() <= MAX_GEOM_VERTICES {
        for &p in &pts {
            scene.expand(p);
        }
        scene.polygons.push(pts);
    }
}

fn parse_wkt_pair(raw: &str) -> Option<(f64, f64)> {
    let mut parts = raw.split_whitespace();
    let x: f64 = parts.next()?.parse().ok()?;
    let y: f64 = parts.next()?.parse().ok()?;
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

fn parse_wkt_ring(raw: &str) -> Option<Vec<(f64, f64)>> {
    let inner = raw.trim().trim_start_matches('(').trim_end_matches(')');
    let mut pts = Vec::new();
    for item in inner.split(',').take(MAX_GEOM_VERTICES) {
        pts.push(parse_wkt_pair(item.trim())?);
    }
    (!pts.is_empty()).then_some(pts)
}

fn split_top_level_groups(raw: &str) -> Vec<&str> {
    let mut groups = Vec::new();
    let mut depth = 0usize;
    let mut start = None;
    for (i, ch) in raw.char_indices() {
        match ch {
            '(' => {
                if depth == 0 {
                    start = Some(i);
                }
                depth += 1;
            }
            ')' if depth > 0 => {
                depth -= 1;
                if depth == 0
                    && let Some(s) = start.take()
                {
                    groups.push(&raw[s..=i]);
                }
            }
            _ => {}
        }
    }
    groups
}

fn parse_wkt(raw: &str) -> Option<GeometryScene> {
    let (head, rest) = raw.split_once('(')?;
    let kind = head.trim().to_ascii_uppercase();
    let inner = rest.strip_suffix(')')?.trim();
    let mut scene = GeometryScene::new(kind.clone());
    match kind.as_str() {
        "POINT" => push_point(&mut scene, parse_wkt_pair(inner)?),
        "LINESTRING" => push_line(&mut scene, parse_wkt_ring(inner)?),
        "POLYGON" => {
            if let Some(first) = split_top_level_groups(inner).first() {
                push_polygon(&mut scene, parse_wkt_ring(first)?);
            }
        }
        "MULTIPOINT" => {
            for item in inner.split(',').take(MAX_GEOM_VERTICES) {
                let cleaned = item.trim().trim_matches(|c| c == '(' || c == ')');
                if let Some(pt) = parse_wkt_pair(cleaned) {
                    push_point(&mut scene, pt);
                }
            }
        }
        "MULTILINESTRING" => {
            for g in split_top_level_groups(inner) {
                if let Some(pts) = parse_wkt_ring(g) {
                    push_line(&mut scene, pts);
                }
            }
        }
        "MULTIPOLYGON" => {
            for poly in split_top_level_groups(inner) {
                let trimmed_poly = poly.trim().strip_prefix('(')?.strip_suffix(')')?;
                if let Some(outer) = split_top_level_groups(trimmed_poly).first()
                    && let Some(pts) = parse_wkt_ring(outer)
                {
                    push_polygon(&mut scene, pts);
                }
            }
        }
        _ => return None,
    }
    scene.finalize()
}

/// Render a parsed WKT/GeoJSON scene onto an auto-fitted GPUI vector canvas.
pub(super) fn render_geometry_preview(scene: GeometryScene) -> Div {
    let (min_x, min_y, max_x, max_y) = scene.bbox;
    let label = scene.kind_label.clone();
    let count = scene.vertex_count();
    let stroke_color: Rgba = accent();
    let fill_color: Hsla = Hsla::from(accent()).opacity(0.20);
    let grid_color: Hsla = Hsla::from(hairline());

    column()
        .w_full()
        .gap_2()
        .child(
            row()
                .flex_wrap()
                .justify_between()
                .gap_x_3()
                .text_xs()
                .text_color(muted())
                .child(tf!("{label} · {count} 顶点", "{label} · {count} vertices"))
                .child(format!(
                    "[{min_x:.2}, {min_y:.2}] → [{max_x:.2}, {max_y:.2}]"
                )),
        )
        .child(
            div()
                .w_full()
                .h(px(190.))
                .rounded(px(6.))
                .border_1()
                .border_color(line())
                .bg(paper())
                .overflow_hidden()
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, win, _| {
                            let pad = 16.0_f32;
                            let w = (f32::from(bounds.size.width) - pad * 2.0).max(1.0);
                            let h = (f32::from(bounds.size.height) - pad * 2.0).max(1.0);
                            let span_x = (max_x - min_x).abs();
                            let span_y = (max_y - min_y).abs();
                            let scale = if span_x < f64::EPSILON && span_y < f64::EPSILON {
                                1.0
                            } else {
                                let sx = if span_x > 0.0 {
                                    w as f64 / span_x
                                } else {
                                    f64::INFINITY
                                };
                                let sy = if span_y > 0.0 {
                                    h as f64 / span_y
                                } else {
                                    f64::INFINITY
                                };
                                sx.min(sy)
                            };
                            let cx = (min_x + max_x) * 0.5;
                            let cy = (min_y + max_y) * 0.5;
                            let project = |(x, y): (f64, f64)| {
                                let px_x = pad + w * 0.5 + ((x - cx) * scale) as f32;
                                let px_y = pad + h * 0.5 - ((y - cy) * scale) as f32;
                                bounds.origin + point(px(px_x), px(px_y))
                            };

                            // Subtle crosshair grid lines.
                            for frac in [0.25_f32, 0.5, 0.75] {
                                let mut hb = PathBuilder::stroke(px(1.0));
                                hb.move_to(
                                    bounds.origin
                                        + point(px(0.), px(f32::from(bounds.size.height) * frac)),
                                );
                                hb.line_to(
                                    bounds.origin
                                        + point(
                                            bounds.size.width,
                                            px(f32::from(bounds.size.height) * frac),
                                        ),
                                );
                                if let Ok(p) = hb.build() {
                                    win.paint_path(p, grid_color);
                                }
                                let mut vb = PathBuilder::stroke(px(1.0));
                                vb.move_to(
                                    bounds.origin
                                        + point(px(f32::from(bounds.size.width) * frac), px(0.)),
                                );
                                vb.line_to(
                                    bounds.origin
                                        + point(
                                            px(f32::from(bounds.size.width) * frac),
                                            bounds.size.height,
                                        ),
                                );
                                if let Ok(p) = vb.build() {
                                    win.paint_path(p, grid_color);
                                }
                            }

                            for ring in &scene.polygons {
                                if let Some((first, rest)) = ring.split_first() {
                                    let mut fill = PathBuilder::fill();
                                    let mut outline = PathBuilder::stroke(px(1.6));
                                    fill.move_to(project(*first));
                                    outline.move_to(project(*first));
                                    for &pt in rest {
                                        let p = project(pt);
                                        fill.line_to(p);
                                        outline.line_to(p);
                                    }
                                    fill.close();
                                    outline.close();
                                    if let Ok(p) = fill.build() {
                                        win.paint_path(p, fill_color);
                                    }
                                    if let Ok(p) = outline.build() {
                                        win.paint_path(p, stroke_color);
                                    }
                                }
                            }

                            for line_pts in &scene.polylines {
                                if let Some((first, rest)) = line_pts.split_first() {
                                    let mut path = PathBuilder::stroke(px(1.8));
                                    path.move_to(project(*first));
                                    for &pt in rest {
                                        path.line_to(project(pt));
                                    }
                                    if let Ok(p) = path.build() {
                                        win.paint_path(p, stroke_color);
                                    }
                                }
                            }

                            for &pt in &scene.points {
                                let center = project(pt);
                                let r = px(4.0);
                                let mut diamond = PathBuilder::fill();
                                diamond.move_to(center + point(px(0.), -r));
                                diamond.line_to(center + point(r, px(0.)));
                                diamond.line_to(center + point(px(0.), r));
                                diamond.line_to(center + point(-r, px(0.)));
                                diamond.close();
                                if let Ok(p) = diamond.build() {
                                    win.paint_path(p, stroke_color);
                                }
                            }
                        },
                    )
                    .size_full(),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::{
        HtmlBlock, extract_html_preview, looks_like_html, looks_like_xml, parse_geometry,
        parse_xml_tree, xml_lines,
    };

    fn written(raw: &str) -> Vec<String> {
        let (nodes, _) = parse_xml_tree(raw).unwrap_or_default();
        xml_lines(&nodes)
            .into_iter()
            .map(|(depth, parts)| {
                let text = parts.into_iter().map(|(_, text)| text).collect::<String>();
                format!("{}{text}", " ".repeat(depth))
            })
            .collect()
    }

    #[test]
    fn test_should_write_xml_lines_with_end_tags() {
        assert_eq!(
            written(r#"<a id="7"><b><c>x</c></b><d/></a>"#),
            [
                r#"<a id="7">"#,
                " <b>",
                "  <c>x</c>",
                " </b>",
                " <d/>",
                "</a>"
            ]
        );
    }

    #[test]
    fn test_should_keep_xml_prefixes_and_text_between_elements() {
        assert_eq!(
            written(r#"<s:a xmlns:s="urn:s" s:id="7">Hi <b>big</b> world<s:c/></s:a>"#),
            [
                r#"<s:a xmlns:s="urn:s" s:id="7">"#,
                " Hi",
                " <b>big</b>",
                " world",
                " <s:c/>",
                "</s:a>"
            ]
        );
    }

    #[test]
    fn test_should_keep_list_items_and_headings_with_inline_tags() {
        assert_eq!(
            extract_html_preview(
                "<h1>All <b>new</b></h1><ul><li>One</li><li><p>Two</p></li></ul><p>End</p>"
            ),
            [
                HtmlBlock::Heading("All new".into()),
                HtmlBlock::Item("One".into()),
                HtmlBlock::Item("Two".into()),
                HtmlBlock::Paragraph("End".into()),
            ]
        );
    }

    #[test]
    fn test_should_parse_xml_tree_and_reject_malformed_xml() {
        let xml = r#"<?xml version="1.0"?><order id="7"><item sku="A1">Book</item></order>"#;
        assert!(looks_like_xml(xml));
        let parsed = parse_xml_tree(xml);
        assert!(parsed.is_some());
        let (nodes, truncated) = parsed.unwrap_or_default();
        assert!(!truncated);
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].tag.as_deref(), Some("order"));
        assert_eq!(nodes[1].tag.as_deref(), Some("item"));
        assert_eq!(nodes[1].text.as_deref(), Some("Book"));

        assert!(parse_xml_tree("<order><unclosed>").is_none());
    }

    #[test]
    fn test_should_strip_scripts_and_extract_html_blocks() {
        let html = "<!DOCTYPE html><html><head><style>body{color:red}</style><script>alert(1)</\
                    script></head><body><h1>Hello</h1><p>World &amp; Tabula</p></body></html>";
        assert!(looks_like_html(html));
        let blocks = extract_html_preview(html);
        assert_eq!(
            blocks,
            vec![
                HtmlBlock::Heading("Hello".into()),
                HtmlBlock::Paragraph("World & Tabula".into()),
            ]
        );
    }

    #[test]
    fn test_should_parse_wkt_and_geojson_geometries() {
        let pt = parse_geometry("SRID=4326;POINT(116.4 39.9)");
        assert!(pt.is_some());
        let pt = pt.as_ref();
        assert_eq!(pt.map(|s| s.points.len()), Some(1));

        let poly = parse_geometry("POLYGON((0 0, 10 0, 10 5, 0 5, 0 0))");
        assert_eq!(poly.as_ref().map(|s| s.bbox), Some((0.0, 0.0, 10.0, 5.0)));

        let geo = parse_geometry(
            r#"{"type":"FeatureCollection","features":[{"type":"Feature","geometry":{"type":"LineString","coordinates":[[1,2],[3,6]]},"properties":{}}]}"#,
        );
        assert_eq!(geo.as_ref().map(|s| s.polylines.len()), Some(1));
        assert_eq!(geo.as_ref().map(|s| s.bbox), Some((1.0, 2.0, 3.0, 6.0)));

        assert!(parse_geometry("not a geometry").is_none());
    }
}
