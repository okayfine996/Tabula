//! The dictionary as A4 sheets.
use std::fmt::Write;

use anyhow::Result;

use super::{Dictionary, attributes, related};
use crate::{
    config::dictionary::{Part, Template},
    i18n::{tf, tr},
    studio::{graphics::print_graphics, html},
};

const WIDTH: f32 = 794.;
const HEIGHT: f32 = 1123.;
const LEFT: f32 = 24.;
const RIGHT: f32 = 770.;
const TOP: f32 = 58.;
const BOTTOM: f32 = 1080.;
const LINE: f32 = 14.;
const TEXT: f32 = 10.;
const MAX_SHEETS: usize = 1_000;
/// A longer cell would not fit on a sheet.
const MAX_LINES: usize = 60;

fn advance(c: char, size: f32) -> f32 {
    let em = match c {
        'i' | 'l' | 'j' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' => 0.3,
        'A'..='Z' | 'm' | 'w' | '@' | '%' | '_' => 0.78,
        c if c.is_ascii() => 0.56,
        _ => 1.,
    };
    em * size
}

fn wrap(text: &str, width: f32, size: f32) -> Vec<String> {
    let mut lines = vec![];
    for source in text.lines() {
        let (mut line, mut used) = (String::new(), 0.);
        for c in source.chars().map(|c| if c == '\t' { ' ' } else { c }) {
            if c.is_control() {
                continue;
            }
            let step = advance(c, size);
            if used + step > width && !line.is_empty() {
                // Break at a space when there is one, so words stay whole.
                let rest = match line.rfind(' ').filter(|i| *i > 0) {
                    Some(i) if c != ' ' => line.split_off(i).trim_start().to_owned(),
                    _ => String::new(),
                };
                lines.push(std::mem::replace(&mut line, rest));
                used = line.chars().map(|c| advance(c, size)).sum();
            }
            line.push(c);
            used += step;
        }
        lines.push(line);
    }
    lines
}

struct Sheets<'a> {
    template: &'a Template,
    title: String,
    done: Vec<String>,
    body: String,
    y: f32,
}

impl Sheets<'_> {
    fn space(&mut self, height: f32) -> bool {
        if self.y + height <= BOTTOM {
            return false;
        }
        self.done.push(std::mem::take(&mut self.body));
        self.y = TOP;
        true
    }

    fn text(&mut self, x: f32, y: f32, size: f32, color: &str, extra: &str, text: &str) {
        let _ = writeln!(
            self.body,
            r#"<text x="{x}" y="{y}" font-size="{size}" fill="{color}" {extra} xml:space="preserve">{}</text>"#,
            html(text)
        );
    }

    fn rule(&mut self, y: f32) {
        let _ = writeln!(
            self.body,
            r##"<line x1="{LEFT}" y1="{y}" x2="{RIGHT}" y2="{y}" stroke="#dce1e5"/>"##
        );
    }

    fn heading(&mut self, text: &str, note: &str) {
        self.space(70.);
        let accent = self.template.theme.colors().0;
        self.y += 24.;
        for line in wrap(text, 560., 15.) {
            self.text(LEFT, self.y, 15., accent, r#"font-weight="bold""#, &line);
            self.y += 18.;
        }
        self.text(
            RIGHT,
            self.y - 18.,
            TEXT,
            "#526575",
            r#"text-anchor="end""#,
            note,
        );
        self.y -= 4.;
    }

    fn paragraph(&mut self, text: &str, extra: &str) {
        for line in wrap(text, RIGHT - LEFT, TEXT) {
            self.space(LINE);
            self.y += LINE;
            self.text(LEFT, self.y - 3., TEXT, "#3b4f5e", extra, &line);
        }
    }

    fn header(&mut self, columns: &[(&str, f32)]) {
        let (accent, fill) = self.template.theme.colors();
        let _ = writeln!(
            self.body,
            r#"<rect x="{LEFT}" y="{}" width="{}" height="20" fill="{fill}"/>"#,
            self.y,
            RIGHT - LEFT
        );
        let mut x = LEFT;
        for (label, width) in columns {
            self.text(
                x + 5.,
                self.y + 14.,
                TEXT,
                accent,
                r#"font-weight="bold""#,
                label,
            );
            x += width;
        }
        self.y += 20.;
        self.rule(self.y);
    }

    fn table(&mut self, columns: &[(&str, f32)], rows: impl IntoIterator<Item = Vec<String>>) {
        self.space(54.);
        self.header(columns);
        for row in rows {
            let cells: Vec<_> = row
                .iter()
                .zip(columns)
                .map(|(text, (_, width))| {
                    let mut lines = wrap(text, width - 10., TEXT);
                    if lines.len() > MAX_LINES {
                        lines.truncate(MAX_LINES);
                        lines.push("…".into());
                    }
                    lines
                })
                .collect();
            let count = cells.iter().map(Vec::len).max().unwrap_or(1).max(1);
            let height = count as f32 * LINE + 8.;
            if self.space(height) {
                self.header(columns);
            }
            let mut x = LEFT;
            for (index, (lines, (_, width))) in cells.iter().zip(columns).enumerate() {
                let extra = if index == 0 {
                    r#"font-weight="bold""#
                } else {
                    ""
                };
                for (i, line) in lines.iter().enumerate() {
                    let y = self.y + 14. + i as f32 * LINE;
                    self.text(x + 5., y, TEXT, "#1c2f41", extra, line);
                }
                x += width;
            }
            self.y += height;
            self.rule(self.y);
        }
        self.y += 6.;
    }

    fn finish(mut self) -> Vec<String> {
        self.done.push(self.body);
        let count = self.done.len();
        let title = wrap(&self.title, 600., 9.)
            .into_iter()
            .next()
            .unwrap_or_default();
        self.done
            .iter()
            .enumerate()
            .map(|(index, body)| {
                format!(
                    r##"<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{HEIGHT}" font-family="Arial, PingFang SC, Noto Sans CJK SC, Microsoft YaHei, sans-serif"><rect width="100%" height="100%" fill="#ffffff"/>
<text x="{LEFT}" y="32" font-size="9" fill="#637786">{}</text><text x="{RIGHT}" y="32" font-size="9" fill="#637786" text-anchor="end">{} / {count}</text>
{body}</svg>"##,
                    html(&title),
                    index + 1
                )
            })
            .collect()
    }
}

impl Dictionary {
    /// Lays out every table and view on A4 sheets.
    ///
    /// # Errors
    /// Returns an error when the document needs too many sheets.
    pub(crate) fn to_pdf(&self, template: &Template) -> Result<Vec<u8>> {
        print_graphics(self.sheets(template), MAX_SHEETS)
    }

    fn columns(template: &Template) -> Vec<(&'static str, f32)> {
        let mut columns = vec![(tr("字段"), 2.), (tr("类型"), 1.7), (tr("约束"), 1.4)];
        for (part, share) in [
            (Part::Defaults, 1.4),
            (Part::References, 1.8),
            (Part::Comments, 2.4),
        ] {
            if template.shows(part) {
                columns.push((part.label(), share));
            }
        }
        let total: f32 = columns.iter().map(|c| c.1).sum();
        for column in &mut columns {
            column.1 *= (RIGHT - LEFT) / total;
        }
        columns
    }

    fn sheets(&self, template: &Template) -> Vec<String> {
        let title = self.title(template).to_owned();
        let mut out = Sheets {
            template,
            title: title.clone(),
            done: vec![],
            body: String::new(),
            y: TOP,
        };
        let accent = template.theme.colors().0;
        for line in wrap(&title, RIGHT - LEFT, 24.) {
            out.y += 30.;
            out.text(LEFT, out.y, 24., accent, r#"font-weight="bold""#, &line);
        }
        out.y += 12.;
        out.paragraph(&format!("{} · {}", self.stats(), self.captured), "");
        if !template.note.trim().is_empty() {
            out.y += 8.;
            out.paragraph(template.note.trim(), "");
        }
        for name in &self.missing {
            out.paragraph(&tf!("未读取对象 {name}", "Object {name} not read"), "");
        }
        let columns = Self::columns(template);
        for object in &self.objects {
            out.heading(&object.name, self.kind(object));
            out.table(
                &columns,
                object.columns.iter().map(|c| {
                    let mut row = vec![c.name.clone(), c.data_type.clone(), attributes(c)];
                    if template.shows(Part::Defaults) {
                        row.push(c.default_value.clone().unwrap_or_default());
                    }
                    if template.shows(Part::References) {
                        row.push(related(object, &c.name));
                    }
                    if template.shows(Part::Comments) {
                        row.push(c.comment.clone().unwrap_or_default());
                    }
                    row
                }),
            );
            if template.shows(Part::Indexes) {
                for index in &object.indexes {
                    out.paragraph(&super::index_line(index), "");
                }
            }
            if template.shows(Part::ForeignKeys) {
                for key in &object.foreign_keys {
                    out.paragraph(&super::key_line(key), "");
                }
            }
            if template.shows(Part::Definitions) && !object.ddl.trim().is_empty() {
                out.y += 6.;
                out.paragraph(object.ddl.trim(), r#"font-family="monospace""#);
            }
        }
        if template.shows(Part::Others) && !self.extra_objects.is_empty() {
            out.heading(tr("其他数据库对象"), "");
            out.table(
                &[(tr("类型"), 160.), (tr("对象"), RIGHT - LEFT - 160.)],
                self.extra_objects
                    .iter()
                    .map(|(kind, name)| vec![kind.clone(), name.clone()]),
            );
        }
        out.finish()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use tokio_util::sync::CancellationToken;

    use super::*;

    #[test]
    fn test_should_wrap_long_text_without_losing_characters() {
        let text = "a_very_long_identifier_without_spaces 然后是一段中文说明 and words";
        let lines = wrap(text, 80., TEXT);
        assert!(lines.len() > 3);
        let joined = lines.concat().replace(' ', "");
        assert_eq!(joined, text.replace(' ', ""));
    }

    #[tokio::test]
    async fn test_should_print_every_object_and_field_on_numbered_sheets() -> Result<()> {
        let db = crate::studio::demo().await?;
        let names = db.driver.list_tables("main").await?;
        let mut report = Dictionary::load(
            &db,
            "Shop".into(),
            names,
            BTreeSet::new(),
            &CancellationToken::new(),
        )
        .await?;
        let copies: Vec<_> = (0..12).flat_map(|_| report.objects.clone()).collect();
        report.objects = copies;
        let mut template = Template {
            title: "销售库 <v2>".into(),
            note: "仅供内部".into(),
            ..Template::default()
        };
        let sheets = report.sheets(&template);
        assert!(sheets.len() > 10);
        let text = sheets.concat();
        assert!(text.contains("销售库 &lt;v2&gt;") && text.contains("仅供内部"));
        assert!(text.contains(&format!("{0} / {0}", sheets.len())));
        for object in &report.objects {
            assert!(text.contains(&html(&object.name)));
            for column in &object.columns {
                let start: String = column.name.chars().take(5).collect();
                assert!(text.contains(&start), "{}", column.name);
            }
        }
        template.hidden = Part::ALL.to_vec();
        assert!(report.sheets(&template).len() < sheets.len());
        report.objects.truncate(3);
        assert!(report.to_pdf(&template)?.starts_with(b"%PDF-"));
        Ok(())
    }
}
