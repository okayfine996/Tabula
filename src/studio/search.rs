//! Search names, DDL and values in a catalog snapshot. Values are counted
//! server-side. Only a drill-down initiated by the user returns actual rows.
use anyhow::{Context, Result, bail, ensure};
use tokio_util::sync::CancellationToken;

use super::{Source, builder::Comparison, check_cancel, quote_identifier};
use crate::{
    db::schema::TableSchema,
    error_text::error_text,
    i18n::{tf, tr},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Names,
    Definitions,
    Values,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MatchMode {
    #[default]
    Contains,
    Exact,
    StartsWith,
    EndsWith,
    WholeWord,
    Regex,
}

impl MatchMode {
    const ALL: [Self; 6] = [
        Self::Contains,
        Self::Exact,
        Self::StartsWith,
        Self::EndsWith,
        Self::WholeWord,
        Self::Regex,
    ];
    /// The database compares values, and it has no common syntax for whole words and
    /// regular expressions.
    const VALUES: [Self; 4] = [
        Self::Contains,
        Self::Exact,
        Self::StartsWith,
        Self::EndsWith,
    ];
    /// The ways to compare that a kind of search supports.
    pub fn of(mode: Mode) -> &'static [Self] {
        match mode {
            Mode::Names | Mode::Definitions => &Self::ALL,
            Mode::Values => &Self::VALUES,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Contains => tr("包含"),
            Self::Exact => tr("完全匹配"),
            Self::StartsWith => tr("开头为"),
            Self::EndsWith => tr("结尾为"),
            Self::WholeWord => tr("全词匹配"),
            Self::Regex => tr("正则"),
        }
    }
}

pub struct Request {
    pub mode: Mode,
    pub match_mode: MatchMode,
    /// Not supported for values, where the database decides about case.
    pub case_sensitive: bool,
    pub needle: String,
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

impl Report {
    pub fn to_csv(&self) -> String {
        let mut out = String::from("table,item,detail,matches\n");
        let esc = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        for hit in &self.hits {
            out.push_str(&format!(
                "{},{},{},{}\n",
                esc(&hit.table),
                esc(&hit.item),
                esc(&hit.detail),
                hit.matches
            ));
        }
        out
    }
}

impl Request {
    fn compile_matcher(&self) -> Result<Option<regex::Regex>> {
        match self.match_mode {
            MatchMode::Regex => {
                ensure!(self.needle.len() <= 256, tr("正则表达式最多 256 字节"));
                let re = regex::RegexBuilder::new(&self.needle)
                    .case_insensitive(!self.case_sensitive)
                    .size_limit(1 << 20)
                    .dfa_size_limit(1 << 20)
                    .build()
                    .context(tr("正则表达式无效"))?;
                Ok(Some(re))
            }
            MatchMode::WholeWord => {
                let pat = format!(r"\b{}\b", regex::escape(&self.needle));
                let re = regex::RegexBuilder::new(&pat)
                    .case_insensitive(!self.case_sensitive)
                    .size_limit(1 << 20)
                    .dfa_size_limit(1 << 20)
                    .build()
                    .context(tr("无法构造全词匹配规则"))?;
                Ok(Some(re))
            }
            _ => Ok(None),
        }
    }

    pub async fn run(self, db: &Source, cancel: &CancellationToken) -> Result<Report> {
        ensure!(
            !self.needle.trim().is_empty() && !self.needle.contains('\0'),
            tr("请输入搜索内容")
        );
        ensure!(!self.objects.is_empty(), tr("没有可搜索的表或视图"));
        ensure!(
            MatchMode::of(self.mode).contains(&self.match_mode)
                && !(self.mode == Mode::Values && self.case_sensitive),
            tr("搜索数据内容不支持此匹配方式")
        );
        let matcher = self.compile_matcher()?;
        let mut report = Report::default();
        for table in &self.objects {
            check_cancel(cancel)?;
            let entries = async {
                let schema = db.schema(table).await?;
                match self.mode {
                    Mode::Names => Ok(self.names(db, &schema, matcher.as_ref())),
                    Mode::Definitions => Ok(self.definition(&schema, matcher.as_ref())),
                    Mode::Values => self.values(db, &schema, cancel).await,
                }
            }
            .await;
            check_cancel(cancel)?;
            match entries {
                Ok(entries) => report.hits.extend(entries),
                Err(e) => report.skipped.push((table.clone(), error_text(&e))),
            }
            report.inspected += 1;
        }
        Ok(report)
    }

    fn matches(&self, haystack: &str, matcher: Option<&regex::Regex>) -> bool {
        if let Some(re) = matcher {
            return re.is_match(haystack);
        }
        let (h, n) = if self.case_sensitive {
            (haystack.to_owned(), self.needle.clone())
        } else {
            (haystack.to_lowercase(), self.needle.to_lowercase())
        };
        match self.match_mode {
            MatchMode::Contains => h.contains(&n),
            MatchMode::Exact => h == n,
            MatchMode::StartsWith => h.starts_with(&n),
            MatchMode::EndsWith => h.ends_with(&n),
            MatchMode::WholeWord | MatchMode::Regex => false,
        }
    }

    fn names(&self, db: &Source, schema: &TableSchema, matcher: Option<&regex::Regex>) -> Vec<Hit> {
        let mut result = vec![];
        let source = db.object(&schema.name);
        let mut push = |item: &str, detail: String| {
            if self.matches(item, matcher) {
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
            tf!(
                "对象 · {} 个字段",
                "Object · Columns: {}",
                schema.columns.len()
            ),
        );
        for col in &schema.columns {
            push(&col.name, tf!("字段 · {}", "Column · {}", col.data_type));
        }
        for index in &schema.indexes {
            push(
                &index.name,
                tf!("索引 · {}", "Index · {}", index.columns.join(", ")),
            );
        }
        for key in &schema.foreign_keys {
            push(
                &key.name,
                tf!(
                    "外键 · {} → {}.{}",
                    "Foreign key · {} → {}.{}",
                    key.column,
                    key.referenced_table,
                    key.referenced_column
                ),
            );
        }
        result
    }

    fn definition(&self, schema: &TableSchema, matcher: Option<&regex::Regex>) -> Vec<Hit> {
        let lines = schema
            .ddl
            .lines()
            .enumerate()
            .filter(|(_, line)| self.matches(line.trim(), matcher))
            .collect::<Vec<_>>();
        match lines.first() {
            None => vec![],
            Some((index, line)) => vec![Hit {
                table: schema.name.clone(),
                item: tf!("第 {} 行", "Line {}", index + 1),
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
        let filter = match self.match_mode {
            MatchMode::Exact => Comparison::Eq.sql(kind, &self.needle, false)?,
            MatchMode::StartsWith => Comparison::Starts.sql(kind, &self.needle, false)?,
            MatchMode::EndsWith => {
                let escaped = self
                    .needle
                    .replace('!', "!!")
                    .replace('%', "!%")
                    .replace('_', "!_");
                format!(
                    "LIKE {} ESCAPE '!'",
                    super::text_literal(kind, &format!("%{escaped}"))
                )
            }
            MatchMode::Contains => Comparison::Contains.sql(kind, &self.needle, false)?,
            MatchMode::WholeWord | MatchMode::Regex => {
                bail!(tr("搜索数据内容不支持此匹配方式"))
            }
        };
        let text = &kind.rules().text;
        let (count, target) = (text.count, text.cast_text);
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
            let counts = counts.rows.first().context(tr("没有返回命中次数"))?;
            ensure!(chunk.len() == counts.len(), tr("命中计数与字段数量不一致"));
            for ((value, col), predicate) in counts.iter().zip(chunk).zip(predicates) {
                let n = value
                    .display()
                    .parse::<u64>()
                    .context(tr("无法解析命中次数"))?;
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
            match_mode: MatchMode::Contains,
            case_sensitive: false,
            needle: "%_'!".into(),
            objects: vec!["missing".into(), "a.b".into()],
        };
        let r = q.run(&source, &CancellationToken::new()).await?;
        assert_eq!(r.inspected, 2);
        assert_eq!(r.skipped.len(), 1);
        assert_eq!(r.hits.len(), 1);
        assert_eq!(r.hits[0].item, "n\"1");
        assert_eq!(r.hits[0].matches, 1);
        assert!(r.to_csv().contains("table,item,detail,matches"));
        let data = source.rows(r.hits[0].sql.as_ref().unwrap()).await?;
        assert_eq!(data.rows.len(), 1);
        assert_eq!(data.rows[0][0].display(), "a%_'!");
        Ok(())
    }
    #[tokio::test]
    async fn test_should_refuse_a_comparison_that_values_do_not_support() -> Result<()> {
        let db = crate::studio::demo().await?;
        let run = async |match_mode, case_sensitive| {
            let request = Request {
                mode: Mode::Values,
                match_mode,
                case_sensitive,
                needle: "an".into(),
                objects: vec!["customers".into()],
            };
            request.run(&db, &CancellationToken::new()).await
        };
        for &mode in MatchMode::of(Mode::Values) {
            assert!(run(mode, false).await?.skipped.is_empty());
        }
        assert!(run(MatchMode::Regex, false).await.is_err());
        assert!(run(MatchMode::WholeWord, false).await.is_err());
        assert!(run(MatchMode::Contains, true).await.is_err());
        Ok(())
    }
    #[tokio::test]
    async fn names_definitions_and_cancel() -> Result<()> {
        let db = crate::studio::demo().await?;
        let cancel = CancellationToken::new();
        let req = |mode: Mode| Request {
            mode,
            match_mode: MatchMode::Contains,
            case_sensitive: false,
            needle: "CUSTOMER_id".into(),
            objects: vec!["orders".into()],
        };
        for mode in [Mode::Names, Mode::Definitions] {
            assert!(!req(mode).run(&db, &cancel).await?.hits.is_empty());
        }
        let whole = Request {
            mode: Mode::Names,
            match_mode: MatchMode::WholeWord,
            case_sensitive: true,
            needle: "customer_id".into(),
            objects: vec!["orders".into()],
        };
        assert_eq!(whole.run(&db, &cancel).await?.hits.len(), 1);
        let starts = Request {
            mode: Mode::Names,
            match_mode: MatchMode::StartsWith,
            case_sensitive: false,
            needle: "cust".into(),
            objects: vec!["orders".into()],
        };
        assert!(!starts.run(&db, &cancel).await?.hits.is_empty());
        let ends = Request {
            mode: Mode::Names,
            match_mode: MatchMode::EndsWith,
            case_sensitive: false,
            needle: "_id".into(),
            objects: vec!["orders".into()],
        };
        assert!(!ends.run(&db, &cancel).await?.hits.is_empty());
        let regex_req = Request {
            mode: Mode::Names,
            match_mode: MatchMode::Regex,
            case_sensitive: false,
            needle: "^order.*|^cust".into(),
            objects: vec!["orders".into()],
        };
        assert!(!regex_req.run(&db, &cancel).await?.hits.is_empty());
        cancel.cancel();
        assert!(req(Mode::Values).run(&db, &cancel).await.is_err());
        Ok(())
    }
}
