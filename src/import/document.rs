//! A sparse row builder keeps fields in first-seen order without repeatedly
//! expanding previous records when a later document introduces a field.
use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};

use super::{DbValue, ImportData, files::check_size, json_to_db_value};
use crate::i18n::{tf, tr};

/// The parser keeps each element, attribute owner and text as a node in memory.
const MAX_NODES: u32 = 8_000_000;

#[derive(Default)]
struct Records {
    columns: Vec<String>,
    index: HashMap<String, usize>,
    rows: Vec<Vec<(usize, DbValue)>>,
}
impl Records {
    fn push(&mut self, fields: impl IntoIterator<Item = (String, DbValue)>) -> Result<()> {
        let mut row = Vec::new();
        let mut seen = HashSet::new();
        for (name, value) in fields {
            ensure!(
                !name.is_empty(),
                tf!(
                    "第 {} 条记录包含空列名",
                    "Record {} has an empty column name",
                    self.rows.len() + 1
                )
            );
            let index = *self.index.entry(name.clone()).or_insert_with(|| {
                self.columns.push(name.clone());
                self.columns.len() - 1
            });
            ensure!(
                seen.insert(index),
                tf!(
                    "第 {} 条记录包含同名字段 {name}",
                    "Record {} has a duplicate column {name}",
                    self.rows.len() + 1
                )
            );
            row.push((index, value));
        }
        check_size(self.rows.len() + 1, self.columns.len())?;
        self.rows.push(row);
        Ok(())
    }
    fn json(&mut self, value: &serde_json::Value) -> Result<()> {
        let object = value
            .as_object()
            .context(tr("每条 JSON 记录都必须是一个对象"))?;
        self.push(object.iter().map(|(k, v)| (k.clone(), json_to_db_value(v))))
    }
    fn finish(self) -> Result<ImportData> {
        ensure!(!self.columns.is_empty(), tr("没有可导入的字段"));
        let rows = self
            .rows
            .into_iter()
            .map(|row| {
                let mut values = vec![DbValue::Null; self.columns.len()];
                for (i, v) in row {
                    values[i] = v
                }
                values
            })
            .collect();
        Ok(ImportData {
            columns: self.columns,
            rows,
        })
    }
}

pub(super) fn json(text: &str, lines: bool) -> Result<ImportData> {
    let mut records = Records::default();
    if lines {
        for (i, line) in text
            .lines()
            .enumerate()
            .filter(|(_, l)| !l.trim().is_empty())
        {
            serde_json::from_str(line)
                .map_err(anyhow::Error::from)
                .and_then(|v| records.json(&v))
                .with_context(|| {
                    tf!("JSON 第 {} 行格式错误", "JSON line {} is not valid", i + 1)
                })?;
        }
    } else {
        let value: serde_json::Value = serde_json::from_str(text)?;
        if let Some(array) = value.as_array() {
            for value in array {
                records.json(value)?
            }
        } else {
            records.json(&value)?
        }
    }
    records.finish()
}

fn xml_value(field: roxmltree::Node<'_, '_>, typed: bool) -> Result<DbValue> {
    ensure!(
        !field.children().any(|n| n.is_element()),
        tr("XML 数据单元格不能包含嵌套元素")
    );
    if matches!(
        field.attribute(("http://www.w3.org/2001/XMLSchema-instance", "nil")),
        Some("true" | "1")
    ) {
        return Ok(DbValue::Null);
    }
    let text = field
        .children()
        .filter(|n| n.is_text())
        .filter_map(|n| n.text())
        .collect::<String>();
    let value = match (typed, field.attribute("encoding")) {
        (true, Some("base64")) => String::from_utf8(STANDARD.decode(&text)?)?,
        _ => text,
    };
    if !typed {
        return Ok(DbValue::Text(value));
    }
    Ok(match field.attribute("type").unwrap_or("text") {
        "null" => DbValue::Null,
        "bool" => DbValue::Bool(value.parse()?),
        "int" => DbValue::Int(value.parse()?),
        "float" => DbValue::Float(value.parse()?),
        "json" => {
            serde_json::from_str::<serde_json::Value>(&value)?;
            DbValue::Json(value)
        }
        "binary" => DbValue::Bytes(STANDARD.decode(value)?),
        "datetime" => DbValue::DateTime(value),
        "text" => DbValue::Text(value),
        ty => bail!(tf!(
            "未知的 XML 单元格类型 {ty}",
            "Unknown XML cell type {ty}"
        )),
    })
}

pub(super) fn xml(text: &str) -> Result<ImportData> {
    let doc = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: MAX_NODES,
            ..Default::default()
        },
    )
    .map_err(|e| match e {
        roxmltree::Error::NodesLimitReached => {
            anyhow!(tr("XML 文件内容过多，请先拆分文件或改用 CSV"))
        }
        e => e.into(),
    })?;
    let root = doc.root_element();
    let typed = root.attribute("format") == Some("tabula-1");
    let mut records = Records::default();
    for (i, row) in root.children().filter(|n| n.is_element()).enumerate() {
        let mut fields = Vec::new();
        ensure!(
            !row.children()
                .any(|n| n.is_text() && n.text().is_some_and(|v| !v.trim().is_empty())),
            tr("XML 根元素下应当是一组记录，每条记录包含字段元素")
        );
        if !typed {
            fields.extend(
                row.attributes()
                    .map(|a| (a.name().to_owned(), DbValue::Text(a.value().to_owned()))),
            );
        }
        for item in row.children().filter(|n| n.is_element()) {
            let tag = item.tag_name().name();
            let name = if matches!(tag, "field" | "column" | "cell") {
                item.attribute("name").unwrap_or(tag)
            } else {
                tag
            };
            let value = xml_value(item, typed).with_context(|| {
                tf!(
                    "XML 记录 {}，字段 {name}",
                    "XML record {}, field {name}",
                    i + 1
                )
            })?;
            fields.push((name.to_owned(), value));
        }
        records.push(fields)?;
    }
    records.finish()
}
