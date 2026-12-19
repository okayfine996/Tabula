//! A dictionary is a reproducible metadata snapshot, never a data export.
use std::{collections::BTreeSet, fmt::Write};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::{Source, check_cancel, html};
use crate::db::schema::{TableColumn, TableSchema};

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
}

pub fn attributes(c: &TableColumn) -> String {
    let mut tags = Vec::new();
    if c.primary_key {
        tags.push("主键");
    }
    if !c.nullable {
        tags.push("非空");
    }
    if !c.extra.trim().is_empty() {
        tags.push(&c.extra);
    }
    tags.join(" · ")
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

impl Dictionary {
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
        };
        for name in names {
            check_cancel(cancel)?;
            let object = async {
                let mut schema = db.schema(&name).await?;
                if dictionary.views.contains(&name) {
                    schema.ddl = db.driver.describe_view(&db.namespace, &name).await?;
                }
                Ok::<_, anyhow::Error>(schema)
            }
            .await;
            match object {
                Ok(schema) => dictionary.objects.push(schema),
                Err(e) => {
                    dictionary.missing.push(name.clone());
                    dictionary.failures.push((name, format!("{e:#}")));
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
        format!(
            "{} 张表 · {views} 个视图 · {columns} 个字段 · {links} 个外键",
            self.objects.len() - views
        )
    }

    fn kind(&self, object: &TableSchema) -> &'static str {
        if self.views.contains(&object.name) {
            "视图"
        } else {
            "表"
        }
    }

    pub fn markdown(&self) -> String {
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
        let mut out = format!(
            "# {} · 数据字典\n\n{} · {}\n\n",
            md(&self.label),
            self.stats(),
            self.captured
        );
        for name in &self.missing {
            let _ = writeln!(out, "> 未读取对象 {}  \n", md(name));
        }
        for s in &self.objects {
            let _ = writeln!(out, "## {} · {}\n", md(&s.name), self.kind(s));
            out.push_str(
                "| 字段 | 类型 | 约束 | 默认值 | 引用 | 注释 |\n| --- | --- | --- | --- | --- | \
                 --- |\n",
            );
            for c in &s.columns {
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {} | {} | {} |",
                    md(&c.name),
                    md(&c.data_type),
                    md(&attributes(c)),
                    md(c.default_value.as_deref().unwrap_or("")),
                    md(&related(s, &c.name)),
                    md(c.comment.as_deref().unwrap_or(""))
                );
            }
            out.push('\n');
            for ix in &s.indexes {
                let _ = writeln!(
                    out,
                    "- {}索引 {} · {} · {}",
                    if ix.unique { "唯一" } else { "" },
                    md(&ix.name),
                    md(&ix.index_type),
                    md(&ix.columns.join(", "))
                );
            }
            out.push('\n');
        }
        out
    }

    pub fn to_html(&self) -> String {
        let mut out = format!(
            r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>{} · 数据字典</title><style>{}</style>
        <body><header id="top"><small>TABULA &nbsp; / &nbsp; 数据字典</small><h1>{}</h1><p>{} · {}</p></header><main><nav><strong>目录</strong>"#,
            html(&self.label),
            include_str!("dictionary.css"),
            html(&self.label),
            self.stats(),
            html(&self.captured)
        );
        for (index, s) in self.objects.iter().enumerate() {
            let _ = write!(out, r##"<a href="#o{index}">{}</a>"##, html(&s.name));
        }
        out.push_str("</nav><div>");
        for name in &self.missing {
            let _ = write!(out, "<p>未读取对象 {}</p>", html(name));
        }
        for (index, s) in self.objects.iter().enumerate() {
            let _ = write!(
                out,
                r##"<section id="o{index}"><h2>{} <small>{}</small></h2>
            <table><thead><tr><th>字段</th><th>类型</th><th>约束</th><th>默认值</th><th>引用</th><th>注释</th></tr></thead><tbody>"##,
                html(&s.name),
                self.kind(s)
            );
            for c in &s.columns {
                let _ = write!(
                    out,
                    "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                    html(&c.name),
                    html(&c.data_type),
                    html(&attributes(c)),
                    html(c.default_value.as_deref().unwrap_or("")),
                    html(&related(s, &c.name)),
                    html(c.comment.as_deref().unwrap_or(""))
                );
            }
            out.push_str("</tbody></table>");
            for ix in &s.indexes {
                let _ = write!(
                    out,
                    "<p>{}索引 <b>{}</b> · {} · {}</p>",
                    if ix.unique { "唯一" } else { "" },
                    html(&ix.name),
                    html(&ix.index_type),
                    html(&ix.columns.join(", "))
                );
            }
            for fk in &s.foreign_keys {
                let _ = write!(
                    out,
                    "<p>外键 <b>{}</b> · {} → {}.{} · 更新 {} · 删除 {}</p>",
                    html(&fk.name),
                    html(&fk.column),
                    html(&fk.referenced_table),
                    html(&fk.referenced_column),
                    html(&fk.on_update),
                    html(&fk.on_delete)
                );
            }
            let _ = write!(
                out,
                r##"<details><summary>查看定义</summary><pre>{}</pre></details><a href="#top">回到顶部 ↑</a></section>"##,
                html(&s.ddl)
            );
        }
        out.push_str("</div></main></body></html>");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        dict.objects[0].columns[0].comment = Some("A|B\n</td><script>".into());
        assert!(dict.markdown().contains("A\\|B<br>"));
        let html = dict.to_html();
        assert!(!html.contains("<script>"));
        assert!(html.contains("customers.id"));
        assert!(html.contains("CREATE VIEW"));
        assert!(html.contains("索引"));
        Ok(())
    }
}
