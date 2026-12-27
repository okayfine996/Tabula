//! A dictionary is a reproducible metadata snapshot, never a data export.
use std::{collections::BTreeSet, fmt::Write};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::{Source, check_cancel, html};
use crate::{
    config::dictionary::{Part, Template},
    db::schema::{ForeignKeySchema, IndexSchema, TableColumn, TableSchema},
    error_text::error_text,
    i18n::{tf, tr},
};

mod pdf;

#[derive(Serialize, Deserialize)]
pub struct Dictionary {
    #[serde(default)]
    pub engine: Option<crate::config::connection::DatabaseKind>,
    pub label: String,
    pub namespace: String,
    pub captured: String,
    pub objects: Vec<TableSchema>,
    pub views: BTreeSet<String>,
    #[serde(skip)]
    pub failures: Vec<(String, String)>,
    #[serde(default)]
    pub missing: Vec<String>,
    #[serde(default)]
    pub extra_objects: Vec<(String, String)>,
}

/// What the database adds to a column, without the word MySQL uses for a default that is an
/// expression. The default itself is shown.
pub fn shown_extra(c: &TableColumn) -> String {
    c.extra
        .split_whitespace()
        .filter(|word| !word.eq_ignore_ascii_case("DEFAULT_GENERATED"))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn attributes(c: &TableColumn) -> String {
    let extra = shown_extra(c);
    let mut tags = Vec::new();
    if c.primary_key {
        tags.push(tr("主键"));
    }
    if !c.nullable {
        tags.push(tr("非空"));
    }
    if !extra.is_empty() {
        tags.push(&extra);
    }
    tags.join(" · ")
}

/// The attributes and the default of a column.
pub fn constraints(c: &TableColumn) -> String {
    let default = c
        .default_value
        .as_ref()
        .map(|value| tf!("默认 {value}", "Default {value}"));
    [Some(attributes(c)), default]
        .into_iter()
        .flatten()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// What a foreign key does on a change, or `None` where it does what every key does by default.
pub fn key_rules(on_update: &str, on_delete: &str) -> Option<String> {
    let rule = |action: &str| {
        let action = action.trim().to_uppercase();
        (!action.is_empty() && action != "NO ACTION").then_some(action)
    };
    let update = rule(on_update).map(|action| tf!("更新 {action}", "Update {action}"));
    let delete = rule(on_delete).map(|action| tf!("删除 {action}", "Delete {action}"));
    let rules = [update, delete].into_iter().flatten().collect::<Vec<_>>();
    (!rules.is_empty()).then(|| rules.join(" · "))
}

pub fn related(schema: &TableSchema, name: &str) -> String {
    schema
        .foreign_keys
        .iter()
        .filter(|fk| fk.column == name)
        .map(|fk| {
            let target = fk
                .referenced_schema
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|s| format!("{s}."))
                .unwrap_or_default();
            format!("{target}{}.{}", fk.referenced_table, fk.referenced_column)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn optional_cell(part: Part, object: &TableSchema, column: &TableColumn) -> String {
    match part {
        Part::Defaults => column.default_value.clone().unwrap_or_default(),
        Part::References => related(object, &column.name),
        Part::Comments => column.comment.clone().unwrap_or_default(),
        Part::Indexes | Part::ForeignKeys | Part::Definitions | Part::Others => String::new(),
    }
}

fn index_line(index: &IndexSchema) -> String {
    tf!(
        "{}索引 {} · {} · {}",
        "{}Index {} · {} · {}",
        if index.unique { tr("唯一") } else { "" },
        index.name,
        index.index_type,
        index.columns.join(", ")
    )
}

fn key_line(key: &ForeignKeySchema) -> String {
    tf!(
        "外键 {} · {} → {}.{} · 更新 {} · 删除 {}",
        "Foreign key {} · {} → {}.{} · update {} · delete {}",
        key.name,
        key.column,
        key.referenced_table,
        key.referenced_column,
        key.on_update,
        key.on_delete
    )
}

impl Dictionary {
    fn title<'a>(&'a self, template: &'a Template) -> &'a str {
        match template.title.trim() {
            "" => &self.label,
            title => title,
        }
    }

    pub async fn load(
        db: &Source,
        label: String,
        names: Vec<String>,
        views: BTreeSet<String>,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        let mut dictionary = Self {
            engine: Some(db.kind.clone()),
            label,
            namespace: db.namespace.clone(),
            captured: chrono::Local::now()
                .format("%Y-%m-%d %H:%M:%S %:z")
                .to_string(),
            objects: vec![],
            views,
            failures: vec![],
            missing: vec![],
            extra_objects: vec![],
        };
        for name in names {
            check_cancel(cancel)?;
            let object = async {
                let mut schema = db.schema(&name).await?;
                if dictionary.views.contains(&name) {
                    schema.ddl = db.view_definition(&name).await?;
                }
                Ok::<_, anyhow::Error>(schema)
            }
            .await;
            match object {
                Ok(schema) => dictionary.objects.push(schema),
                Err(e) => {
                    dictionary.missing.push(name.clone());
                    dictionary.failures.push((name, error_text(&e)));
                }
            }
        }
        let available = super::object::Kind::available(&db.kind);
        for kind in [
            super::object::Kind::Trigger,
            super::object::Kind::Function,
            super::object::Kind::Procedure,
            super::object::Kind::Sequence,
            super::object::Kind::Materialized,
        ] {
            if !available.contains(&kind) {
                continue;
            }
            check_cancel(cancel)?;
            if let Ok(items) = super::object::list(db, kind).await {
                for item in items.into_iter().take(200) {
                    dictionary
                        .extra_objects
                        .push((kind.label().to_owned(), item.display()));
                }
            }
        }
        check_cancel(cancel)?;
        Ok(dictionary)
    }

    pub fn stats(&self) -> String {
        let views = self
            .objects
            .iter()
            .filter(|s| self.views.contains(&s.name))
            .count();
        let columns = self.objects.iter().map(|s| s.columns.len()).sum::<usize>();
        let links = self
            .objects
            .iter()
            .map(|s| s.foreign_keys.len())
            .sum::<usize>();
        tf!(
            "{} 张表 · {views} 个视图 · {columns} 个字段 · {links} 个外键",
            "Tables: {} · Views: {views} · Columns: {columns} · Foreign keys: {links}",
            self.objects.len() - views
        )
    }

    fn kind(&self, object: &TableSchema) -> &'static str {
        if self.views.contains(&object.name) {
            tr("视图")
        } else {
            tr("表")
        }
    }

    pub(crate) fn markdown(&self, template: &Template) -> String {
        fn md(s: &str) -> String {
            let mut out = String::new();
            for c in html(s).chars() {
                match c {
                    '\r' => (),
                    '\n' => out.push_str("<br>"),
                    '\\' | '\u{60}' | '*' | '_' | '|' | '#' | '[' | ']' | '~' => {
                        out.push('\\');
                        out.push(c);
                    }
                    _ => out.push(c),
                }
            }
            out
        }
        let mut out = tf!(
            "# {} · 数据字典\n\n{} · {}\n\n",
            "# {} · Data dictionary\n\n{} · {}\n\n",
            md(self.title(template)),
            self.stats(),
            self.captured
        );
        if !template.note.trim().is_empty() {
            let _ = writeln!(out, "{}\n", md(template.note.trim()));
        }
        let optional: Vec<_> = [Part::Defaults, Part::References, Part::Comments]
            .into_iter()
            .filter(|part| template.shows(*part))
            .collect();
        for name in &self.missing {
            let _ = writeln!(
                out,
                "{}",
                tf!(
                    "> 未读取对象 {}  \n",
                    "> Objects not read: {}  \n",
                    md(name)
                )
            );
        }
        for s in &self.objects {
            let _ = writeln!(out, "## {} · {}\n", md(&s.name), self.kind(s));
            out.push_str(tr("| 字段 | 类型 | 约束 |"));
            for part in &optional {
                let _ = write!(out, " {} |", part.label());
            }
            let _ = writeln!(out, "\n|{}", " --- |".repeat(3 + optional.len()));
            for c in &s.columns {
                let _ = write!(
                    out,
                    "| {} | {} | {} |",
                    md(&c.name),
                    md(&c.data_type),
                    md(&attributes(c))
                );
                for part in &optional {
                    let _ = write!(out, " {} |", md(&optional_cell(*part, s, c)));
                }
                out.push('\n');
            }
            out.push('\n');
            if template.shows(Part::Indexes) {
                for ix in &s.indexes {
                    let _ = writeln!(out, "- {}", md(&index_line(ix)));
                }
            }
            if template.shows(Part::ForeignKeys) {
                for key in &s.foreign_keys {
                    let _ = writeln!(out, "- {}", md(&key_line(key)));
                }
            }
            out.push('\n');
        }
        if template.shows(Part::Others) && !self.extra_objects.is_empty() {
            let _ = writeln!(
                out,
                "{}",
                tf!("## 其他数据库对象\n", "## Other database objects\n")
            );
            let _ = writeln!(
                out,
                "{}",
                tf!(
                    "| 类型 | 对象 |\n| --- | --- |",
                    "| Type | Object |\n| --- | --- |"
                )
            );
            for (kind_label, name) in &self.extra_objects {
                let _ = writeln!(out, "| {} | {} |", md(kind_label), md(name));
            }
            out.push('\n');
        }
        out
    }

    pub(crate) fn to_html(&self, template: &Template) -> String {
        let (accent, head) = template.theme.colors();
        let title = html(self.title(template));
        let optional: Vec<_> = [Part::Defaults, Part::References, Part::Comments]
            .into_iter()
            .filter(|part| template.shows(*part))
            .collect();
        let mut out = tf!(
            r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>{} · 数据字典</title><style>:root{{--accent:{accent};--head:{head}}}{}</style>
        <body><header id="top"><small>TABULA &nbsp; / &nbsp; 数据字典</small><h1>{}</h1><p>{} · {}</p></header><main><nav><strong>目录</strong>"#,
            r#"<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>{} · Data dictionary</title><style>:root{{--accent:{accent};--head:{head}}}{}</style>
        <body><header id="top"><small>TABULA &nbsp; / &nbsp; Data dictionary</small><h1>{}</h1><p>{} · {}</p></header><main><nav><strong>Contents</strong>"#,
            title,
            include_str!("dictionary.css"),
            title,
            self.stats(),
            html(&self.captured)
        );
        for (index, s) in self.objects.iter().enumerate() {
            let _ = write!(out, r##"<a href="#o{index}">{}</a>"##, html(&s.name));
        }
        out.push_str("</nav><div>");
        for line in template.note.lines().filter(|line| !line.trim().is_empty()) {
            let _ = write!(out, "<p>{}</p>", html(line));
        }
        for name in &self.missing {
            let _ = write!(
                out,
                "{}",
                tf!(
                    "<p>未读取对象 {}</p>",
                    "<p>Objects not read: {}</p>",
                    html(name)
                )
            );
        }
        for (index, s) in self.objects.iter().enumerate() {
            let _ = write!(
                out,
                "{}",
                tf!(
                    r##"<section id="o{index}"><h2>{} <small>{}</small></h2>
            <table><thead><tr><th>字段</th><th>类型</th><th>约束</th>"##,
                    r##"<section id="o{index}"><h2>{} <small>{}</small></h2>
            <table><thead><tr><th>Column</th><th>Type</th><th>Constraint</th>"##,
                    html(&s.name),
                    self.kind(s)
                )
            );
            for part in &optional {
                let _ = write!(out, "<th>{}</th>", part.label());
            }
            out.push_str("</tr></thead><tbody>");
            for c in &s.columns {
                let _ = write!(
                    out,
                    "<tr><td>{}</td><td>{}</td><td>{}</td>",
                    html(&c.name),
                    html(&c.data_type),
                    html(&attributes(c))
                );
                for part in &optional {
                    let _ = write!(out, "<td>{}</td>", html(&optional_cell(*part, s, c)));
                }
                out.push_str("</tr>");
            }
            out.push_str("</tbody></table>");
            if template.shows(Part::Indexes) {
                for ix in &s.indexes {
                    let _ = write!(out, "<p>{}</p>", html(&index_line(ix)));
                }
            }
            if template.shows(Part::ForeignKeys) {
                for key in &s.foreign_keys {
                    let _ = write!(out, "<p>{}</p>", html(&key_line(key)));
                }
            }
            if template.shows(Part::Definitions) {
                let _ = write!(
                    out,
                    "{}",
                    tf!(
                        "<details><summary>查看定义</summary><pre>{}</pre></details>",
                        "<details><summary>View definition</summary><pre>{}</pre></details>",
                        html(&s.ddl)
                    )
                );
            }
            out.push_str(tr(r##"<a href="#top">回到顶部 ↑</a></section>"##));
        }
        if template.shows(Part::Others) && !self.extra_objects.is_empty() {
            out.push_str(tr("<section><h2>其他数据库对象</\
                             h2><table><thead><tr><th>类型</th><th>对象</th></tr></\
                             thead><tbody>"));
            for (kind_label, name) in &self.extra_objects {
                let _ = write!(
                    out,
                    "<tr><td>{}</td><td>{}</td></tr>",
                    html(kind_label),
                    html(name)
                );
            }
            out.push_str("</tbody></table></section>");
        }
        out.push_str("</div></main></body></html>");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_describe_a_default_without_the_word_mysql_adds() {
        let column = |extra: &str, default: Option<&str>| TableColumn {
            name: "at".into(),
            data_type: "timestamp".into(),
            nullable: true,
            default_value: default.map(Into::into),
            primary_key: false,
            extra: extra.into(),
            comment: None,
        };
        let stamped = column(
            "DEFAULT_GENERATED on update CURRENT_TIMESTAMP",
            Some("CURRENT_TIMESTAMP"),
        );
        assert_eq!(shown_extra(&stamped), "on update CURRENT_TIMESTAMP");
        assert!(constraints(&stamped).starts_with("on update CURRENT_TIMESTAMP · "));
        assert!(constraints(&stamped).ends_with(" CURRENT_TIMESTAMP"));
        assert_eq!(constraints(&column("DEFAULT_GENERATED", None)), "");
    }

    #[tokio::test]
    async fn catalog_reports_include_views_indexes_and_relationships() -> Result<()> {
        let db = crate::studio::demo().await?;
        let mut names = db.driver.list_tables("main").await?;
        let views = db.driver.list_views("main").await?;
        names.extend(views.clone());
        names.push("absent".into());
        let mut dict = Dictionary::load(
            &db,
            "Shop <script>".into(),
            names,
            views.into_iter().collect(),
            &CancellationToken::new(),
        )
        .await?;
        assert_eq!(dict.objects.len(), 10);
        assert_eq!(dict.failures.len(), 1);
        let template = Template::default();
        dict.objects[0].columns[0].comment = Some("A|B\n</td><script>".into());
        assert!(dict.markdown(&template).contains("A\\|B<br>"));
        let html = dict.to_html(&template);
        assert!(!html.contains("<script>"));
        assert!(html.contains("customers.id"));
        assert!(html.contains("CREATE VIEW"));
        assert!(html.contains("索引"));
        let pdf = dict.to_pdf(&template)?;
        assert!(pdf.starts_with(b"%PDF-"));
        let short = Template {
            title: "<b>".into(),
            hidden: Part::ALL.to_vec(),
            ..template
        };
        let html = dict.to_html(&short);
        assert!(html.contains("&lt;b&gt;") && !html.contains("CREATE VIEW"));
        assert!(!html.contains("customers.id") && !html.contains("<th>默认值"));
        assert!(!dict.markdown(&short).contains("A\\|B"));
        Ok(())
    }
}
