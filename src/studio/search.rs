//! Search names, DDL and values in a catalog snapshot. Values are counted
//! server-side. Only a drill-down initiated by the user returns actual rows.
use anyhow::{Context, Result, ensure};
use tokio_util::sync::CancellationToken;

use super::{Source, builder::Comparison, check_cancel, quote_identifier};
use crate::{config::connection::DatabaseKind, db::schema::TableSchema};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Names,
    Definitions,
    Values,
}

pub struct Request {
    pub mode: Mode,
    pub needle: String,
    pub exact: bool,
    pub objects: Vec<String>,
}

#[derive(Debug)]
pub struct Hit {
    pub table: String,
    pub item: String,
    pub detail: String,
    pub sql: Option<String>,
    pub matches: u64,
}

#[derive(Default)]
pub struct Report {
    pub hits: Vec<Hit>,
    pub skipped: Vec<(String, String)>,
    pub inspected: usize,
}

impl Request {
    pub async fn run(self, db: &Source, cancel: &CancellationToken) -> Result<Report> {
        ensure!(
            !self.needle.trim().is_empty() && !self.needle.contains('\0'),
            "请输入搜索内容"
        );
        ensure!(!self.objects.is_empty(), "没有可搜索的表或视图");
        let mut report = Report::default();
        for table in &self.objects {
            check_cancel(cancel)?;
            let entries = async {
                let schema = db.schema(table).await?;
                match self.mode {
                    Mode::Names => Ok(self.names(db, &schema)),
                    Mode::Definitions => Ok(self.definition(&schema)),
                    Mode::Values => self.values(db, &schema, cancel).await,
                }
            }
            .await;
            check_cancel(cancel)?;
            match entries {
                Ok(entries) => report.hits.extend(entries),
                Err(e) => report.skipped.push((table.clone(), format!("{e:#}"))),
            }
            report.inspected += 1;
        }
        Ok(report)
    }

    fn matches(&self, haystack: &str) -> bool {
        let needle = self.needle.to_lowercase();
        if self.exact {
            haystack.to_lowercase() == needle
        } else {
            haystack.to_lowercase().contains(&needle)
        }
    }

    fn names(&self, db: &Source, schema: &TableSchema) -> Vec<Hit> {
        let mut result = vec![];
        let source = db.object(&schema.name);
        let mut push = |item: &str, detail: String| {
            if self.matches(item) {
                result.push(Hit {
                    table: schema.name.clone(),
                    item: item.to_owned(),
                    detail,
                    sql: Some(db.limited("*", &source, 100) + ";"),
                    matches: 1,
                });
            }
        };
        push(
            &schema.name,
            format!("对象 · {} 个字段", schema.columns.len()),
        );
        for col in &schema.columns {
            push(&col.name, format!("字段 · {}", col.data_type));
        }
        for index in &schema.indexes {
            push(&index.name, format!("索引 · {}", index.columns.join(", ")));
        }
        for key in &schema.foreign_keys {
            push(
                &key.name,
                format!(
                    "外键 · {} → {}.{}",
                    key.column, key.referenced_table, key.referenced_column
                ),
            );
        }
        result
    }

    fn definition(&self, schema: &TableSchema) -> Vec<Hit> {
        let lines = schema
            .ddl
            .lines()
            .enumerate()
            .filter(|(_, line)| self.matches(line.trim()))
            .collect::<Vec<_>>();
        match lines.first() {
            None => vec![],
            Some((index, line)) => vec![Hit {
                table: schema.name.clone(),
                item: format!("第 {} 行", index + 1),
                detail: line.trim().chars().take(260).collect(),
                sql: Some(schema.ddl.clone()),
                matches: lines.len() as u64,
            }],
        }
    }

    async fn values(
        &self,
        db: &Source,
        schema: &TableSchema,
        cancel: &CancellationToken,
    ) -> Result<Vec<Hit>> {
        let mut result = vec![];
        let kind = &db.kind;
        let source = db.object(&schema.name);
        let op = if self.exact {
            Comparison::Eq
        } else {
            Comparison::Contains
        };
        let filter = op.sql(kind, &self.needle, false)?;
        let count = if *kind == DatabaseKind::SqlServer {
            "COUNT_BIG"
        } else {
            "COUNT"
        };
        let target = match kind {
            DatabaseKind::Mysql => "CHAR",
            DatabaseKind::SqlServer => "NVARCHAR(MAX)",
            _ => "TEXT",
        };
        let cols = schema
            .columns
            .iter()
            .filter(|c| {
                let ty = c.data_type.to_ascii_uppercase();
                !["BLOB", "BINARY", "BYTEA", "IMAGE", "GEOMETRY", "GEOGRAPHY"]
                    .iter()
                    .any(|needle| ty.contains(needle))
            })
            .collect::<Vec<_>>();
        for chunk in cols.chunks(32) {
            check_cancel(cancel)?;
            let predicates = chunk
                .iter()
                .map(|col| {
                    let name = quote_identifier(kind, &col.name);
                    format!("CAST({name} AS {target}) {filter}")
                })
                .collect::<Vec<_>>();
            let projection = predicates
                .iter()
                .enumerate()
                .map(|(i, p)| format!("{count}(CASE WHEN {p} THEN 1 END) AS n{i}"))
                .collect::<Vec<_>>()
                .join(",\n");
            let counts = db
                .rows(&format!("SELECT {projection}\nFROM {source}"))
                .await?;
            let counts = counts.rows.first().context("没有返回命中次数")?;
            ensure!(chunk.len() == counts.len(), "命中计数与字段数量不一致");
            for ((value, col), predicate) in counts.iter().zip(chunk).zip(predicates) {
                let n = value.display().parse::<u64>().context("无法解析命中次数")?;
                if n > 0 {
                    result.push(Hit {
                        table: schema.name.clone(),
                        item: col.name.clone(),
                        detail: col.data_type.clone(),
                        matches: n,
                        sql: Some(
                            db.limited("*", &format!("{source}\nWHERE {predicate}"), 200) + ";",
                        ),
                    });
                }
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn count_and_open_literal_matches() -> Result<()> {
        let source = crate::studio::demo().await?;
        source
            .rows(r#"CREATE TABLE "a.b" ("n""1" TEXT, n2 TEXT, file BLOB)"#)
            .await?;
        source
            .rows(r#"INSERT INTO "a.b" VALUES ('a%_''!', 'aX''!', X'255F'),('a','a',NULL)"#)
            .await?;
        let q = Request {
            mode: Mode::Values,
            needle: "%_'!".into(),
            exact: false,
            objects: vec!["missing".into(), "a.b".into()],
        };
        let r = q.run(&source, &CancellationToken::new()).await?;
        assert_eq!(r.inspected, 2);
        assert_eq!(r.skipped.len(), 1);
        assert_eq!(r.hits.len(), 1);
        assert_eq!(r.hits[0].item, "n\"1");
        assert_eq!(r.hits[0].matches, 1);
        let data = source.rows(r.hits[0].sql.as_ref().unwrap()).await?;
        assert_eq!(data.rows.len(), 1);
        assert_eq!(data.rows[0][0].display(), "a%_'!");
        Ok(())
    }
    #[tokio::test]
    async fn names_definitions_and_cancel() -> Result<()> {
        let db = crate::studio::demo().await?;
        let cancel = CancellationToken::new();
        let req = |mode: Mode| Request {
            mode,
            needle: "CUSTOMER_id".into(),
            exact: false,
            objects: vec!["orders".into()],
        };
        for mode in [Mode::Names, Mode::Definitions] {
            assert!(!req(mode).run(&db, &cancel).await?.hits.is_empty());
        }
        cancel.cancel();
        assert!(req(Mode::Values).run(&db, &cancel).await.is_err());
        Ok(())
    }
}
