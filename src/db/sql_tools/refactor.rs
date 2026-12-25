//! Use AST positions to locate declarations and projection wildcards.
//! Only one SELECT scope is supported. Refuse shadowing instead of guessing.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{anyhow, bail};
use sqlparser::{
    ast::{Ident, SelectItem, SelectItemQualifiedWildcardKind, SetExpr, Statement, TableFactor},
    parser::ParserError,
};

use super::{parse::parse, *};
use crate::{
    db::{quote_identifier, schema::TableSchema},
    engine::TableName,
    i18n::{tf, tr},
};

pub struct Relation {
    pub name: String,
    schema: Option<String>,
    pub alias: Option<String>,
    qualifier: String,
    pub definition: Range<usize>,
    pub references: Vec<Range<usize>>,
    ambiguous: bool,
}

impl Relation {
    pub fn source(&self, kind: &Db, namespace: &str) -> Result<String> {
        if let Some(schema) = &self.schema {
            if matches!(kind.rules().text.table_name, TableName::WithSchema(_)) {
                return Ok(format!("{schema}.{}", self.name));
            }
            ensure!(
                schema == namespace
                    || matches!(
                        kind.rules().text.table_name,
                        TableName::Within(name) if schema.eq_ignore_ascii_case(name)
                    ),
                tf!(
                    "请切换到 {schema} 后再展开字段",
                    "Switch to {schema} before you expand the columns"
                )
            );
        }
        Ok(self.name.clone())
    }
    pub fn symbol(&self) -> &str {
        self.alias.as_ref().unwrap_or(&self.name)
    }
    pub fn at(&self, offset: usize) -> bool {
        std::iter::once(&self.definition)
            .chain(&self.references)
            .any(|r| r.start <= offset && r.end >= offset)
    }
}
struct Star {
    bytes: Range<usize>,
    relation: Option<usize>,
}

pub struct Query {
    kind: Db,
    pub sql: String,
    pub tables: Vec<Relation>,
    stars: Vec<Star>,
    merged: bool,
}
fn folded(kind: &Db, word: &str, quoted: bool) -> String {
    if kind.rules().lexical.quoted_case && quoted {
        word.into()
    } else {
        word.to_ascii_lowercase()
    }
}

fn field_name(kind: &Db, id: &Ident) -> String {
    if kind.rules().lexical.quoted_case && id.quote_style.is_none() {
        id.value.to_ascii_lowercase()
    } else {
        id.value.clone()
    }
}

fn read(sql: &str, kind: &Db) -> Result<Vec<Statement>> {
    parse(sql, kind.engine().parser(), 64).map_err(|error| match error {
        ParserError::RecursionLimitExceeded => anyhow!(tr("SQL 过长或嵌套过深")),
        error => error.into(),
    })
}

impl Query {
    pub fn analyze(sql: String, kind: &Db) -> Result<Self> {
        ensure!(
            sql.len() <= 256 * 1024,
            tr("请只选择一条不超过 256 KiB 的查询")
        );
        let statements = read(&sql, kind).context(tr("请先选择完整的 SELECT 语句"))?;
        let [Statement::Query(query)] = statements.as_slice() else {
            bail!(tr("请选择一条 SELECT 查询"));
        };
        let SetExpr::Select(select) = query.body.as_ref() else {
            bail!(tr("请分别选择联合查询中的 SELECT 语句"));
        };
        ensure!(
            query.with.is_none() && select.into.is_none() && !select.from.is_empty(),
            tr("请选择包含 FROM 表名的独立 SELECT 语句")
        );
        let input = scan(&sql, kind)?;
        ensure!(
            !input
                .iter()
                .any(|i| i.trivia() && meaningful_comment(&sql[i.bytes.clone()])),
            tr("请先核对含执行提示的查询")
        );
        let code = input.iter().filter(|i| !i.trivia()).collect::<Vec<_>>();
        let count = |value: &str| {
            code.iter().filter(|t|matches!(&t.token,Token::Word(w) if w.quote_style.is_none()&&w.value.eq_ignore_ascii_case(value))).count()
        };
        ensure!(
            count("SELECT") == 1,
            tr("嵌套查询请单独选中要修改的 SELECT 语句")
        );
        let merged = count("USING") + count("NATURAL") > 0;
        let find = |loc: Location| {
            code.iter()
                .find(|t| t.start == loc)
                .map(|t| t.bytes.clone())
                .context(tr("无法匹配源文本位置"))
        };
        let mut declarations = BTreeSet::new();
        let mut tables: Vec<Relation> = vec![];
        let mut by_name = BTreeMap::new();
        for table in select
            .from
            .iter()
            .flat_map(|f| std::iter::once(&f.relation).chain(f.joins.iter().map(|j| &j.relation)))
        {
            let TableFactor::Table {
                name,
                alias,
                args: None,
                ..
            } = table
            else {
                bail!(tr("仅可重构直接引用表或视图的查询"));
            };
            ensure!(
                alias
                    .as_ref()
                    .is_none_or(|a| a.columns.is_empty() && a.at.is_none()),
                tr("暂不支持带字段列表的别名")
            );
            let names = name
                .0
                .iter()
                .map(|n| n.as_ident().context(tr("需要静态表名")))
                .collect::<Result<Vec<_>>>()?;
            ensure!((1..=2).contains(&names.len()), tr("仅支持当前库中的表"));
            for id in &names {
                declarations.insert(find(id.span.start)?.start);
            }
            let id = names[names.len() - 1];
            let def = alias.as_ref().map_or(id, |a| &a.name);
            let definition = find(def.span.start)?;
            declarations.insert(definition.start);
            let key = folded(kind, &def.value, def.quote_style.is_some());
            ensure!(
                by_name.insert(key, tables.len()).is_none(),
                tr("存在重复表名，请给每张表起不同别名")
            );
            tables.push(Relation {
                name: field_name(kind, id),
                schema: (names.len() == 2).then(|| field_name(kind, names[0])),
                alias: alias.as_ref().map(|a| a.name.value.clone()),
                qualifier: sql[definition.clone()].into(),
                definition,
                references: vec![],
                ambiguous: false,
            });
        }
        for (i, token) in code.iter().enumerate() {
            let Token::Word(word) = &token.token else {
                continue;
            };
            if declarations.contains(&token.bytes.start)
                || i > 0 && matches!(code[i - 1].token, Token::Period)
            {
                continue;
            }
            let key = folded(kind, &word.value, word.quote_style.is_some());
            if let Some(&index) = by_name.get(&key) {
                let tbl = &mut tables[index];
                if code
                    .get(i + 1)
                    .is_some_and(|next| matches!(next.token, Token::Period))
                {
                    if code
                        .get(i + 3)
                        .is_some_and(|t| matches!(t.token, Token::Period | Token::LParen))
                    {
                        tbl.ambiguous = true;
                    }
                    tbl.references.push(token.bytes.clone());
                } else {
                    tbl.ambiguous = true;
                }
            }
        }
        let mut stars = vec![];
        for projection in &select.projection {
            let (relation, opts) = match projection {
                SelectItem::Wildcard(options) => (None, options),
                SelectItem::QualifiedWildcard(
                    SelectItemQualifiedWildcardKind::ObjectName(name),
                    options,
                ) if name.0.len() == 1 => {
                    let id = name.0[0].as_ident().context(tr("无法识别通配符前的表名"))?;
                    let key = folded(kind, &id.value, id.quote_style.is_some());
                    let index = *by_name
                        .get(&key)
                        .context(tr("未找到通配符对应的表名或别名"))?;
                    (Some(index), options)
                }
                _ => continue,
            };
            ensure!(
                opts.opt_ilike.is_none()
                    && opts.opt_exclude.is_none()
                    && opts.opt_except.is_none()
                    && opts.opt_replace.is_none()
                    && opts.opt_rename.is_none()
                    && opts.opt_alias.is_none(),
                tr("暂不展开带选项的通配符")
            );
            let bytes = find(opts.wildcard_token.0.span.start)?;
            ensure!(&sql[bytes.clone()] == "*", tr("无法定位通配符"));
            stars.push(Star { bytes, relation });
        }
        Ok(Query {
            kind: kind.clone(),
            sql,
            tables,
            stars,
            merged,
        })
    }

    pub fn wildcard_count(&self) -> usize {
        self.stars.len()
    }

    /// Wrap this query into a CTE: `WITH <cte_name> AS (...) SELECT * FROM <cte_name>;`.
    pub fn extract_to_cte(&self, cte_name: &str) -> Result<String> {
        let name = cte_name.trim();
        ensure!(
            !name.is_empty() && !name.chars().any(char::is_control),
            tr("请输入有效的 CTE 名称")
        );
        ensure!(
            !self
                .tables
                .iter()
                .any(|t| t.name.eq_ignore_ascii_case(name) || t.symbol().eq_ignore_ascii_case(name)),
            tr("CTE 名称与已有表名或别名重复")
        );
        let quoted = quote_identifier(&self.kind, name);
        let inner = self.sql.trim().trim_end_matches(';').trim();
        let indented = inner
            .lines()
            .map(|line| format!("    {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let out = format!("WITH {quoted} AS (\n{indented}\n)\nSELECT * FROM {quoted};");
        read(&out, &self.kind).context(tr("无法验证生成的 CTE 语句"))?;
        Ok(out)
    }

    /// Qualify unambiguous unqualified column identifiers using loaded table schemas.
    pub fn qualify_columns(&self, schemas: &BTreeMap<usize, TableSchema>) -> Result<String> {
        let mut column_owners: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (idx, table) in self.tables.iter().enumerate() {
            let schema = schemas.get(&idx).with_context(|| {
                tf!(
                    "尚未读取 {} 的字段",
                    "The columns of {} have not been read",
                    table.name
                )
            })?;
            for col in &schema.columns {
                column_owners
                    .entry(col.name.to_ascii_lowercase())
                    .or_default()
                    .push(idx);
            }
        }
        let input = scan(&self.sql, &self.kind)?;
        let code = input.iter().filter(|i| !i.trivia()).collect::<Vec<_>>();
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        for (i, tok) in code.iter().enumerate() {
            let Token::Word(word) = &tok.token else {
                continue;
            };
            if word.quote_style.is_none() && word.keyword != sqlparser::keywords::Keyword::NoKeyword
            {
                continue;
            }
            if i > 0
                && (matches!(code[i - 1].token, Token::Period)
                    || matches!(
                        &code[i - 1].token,
                        Token::Word(w)
                            if w.value.eq_ignore_ascii_case("AS")
                                || w.value.eq_ignore_ascii_case("FROM")
                                || w.value.eq_ignore_ascii_case("JOIN")
                    ))
            {
                continue;
            }
            if self.tables.iter().any(|t| t.at(tok.bytes.start)) {
                continue;
            }
            if code
                .get(i + 1)
                .is_some_and(|next| matches!(next.token, Token::Period | Token::LParen))
            {
                continue;
            }
            let key = word.value.to_ascii_lowercase();
            let Some(owners) = column_owners.get(&key) else {
                continue;
            };
            if owners.len() == 1 {
                let table = &self.tables[owners[0]];
                edits.push((
                    tok.bytes.clone(),
                    format!("{}.{}", table.qualifier, &self.sql[tok.bytes.clone()]),
                ));
            }
        }
        let mut out = self.sql.clone();
        for (range, replacement) in edits.into_iter().rev() {
            out.replace_range(range, &replacement);
        }
        read(&out, &self.kind).context(tr("无法验证限定列后的 SQL"))?;
        Ok(out)
    }

    pub fn rename(&self, index: usize, name: &str) -> Result<String> {
        let table = self
            .tables
            .get(index)
            .context(tr("请先选择要修改的表别名"))?;
        ensure!(table.alias.is_some(), tr("仅可重命名显式或隐式表别名"));
        ensure!(
            !table.ambiguous,
            tr("存在同名的独立标识符或多级引用，请先消除歧义")
        );
        let name = name.trim();
        ensure!(
            !name.is_empty() && !name.chars().any(char::is_control),
            tr("请输入新别名")
        );
        ensure!(
            self.kind.rules().text.name_limit.allows(name),
            tr("新别名过长")
        );
        ensure!(!self.tables.iter().any(|t|t.symbol().eq_ignore_ascii_case(name)||t.name.eq_ignore_ascii_case(name)),tr("新别名与已有表名或别名重复"));
        let replacement = quote_identifier(&self.kind, name);
        let mut edits = table.references.clone();
        edits.push(table.definition.clone());
        edits.sort_by_key(|r| r.start);
        let mut out = self.sql.clone();
        for range in edits.into_iter().rev() {
            out.replace_range(range, &replacement);
        }
        read(&out, &self.kind).context(tr("无法验证重命名后的 SQL"))?;
        Ok(out)
    }

    pub fn expand(&self, schemas: &BTreeMap<usize, TableSchema>) -> Result<String> {
        ensure!(!self.stars.is_empty(), tr("当前查询没有可展开的投影通配符"));
        let mut result = self.sql.clone();
        for star in self.stars.iter().rev() {
            ensure!(
                star.relation.is_some() || !self.merged,
                tr("USING 或 NATURAL JOIN 会合并同名字段，请用表别名限定 *")
            );
            let mut fields = Vec::new();
            for (i, table) in self.tables.iter().enumerate() {
                if star.relation.is_some_and(|n| n != i) {
                    continue;
                }
                let schema = schemas.get(&i).with_context(|| {
                    tf!(
                        "尚未读取 {} 的字段",
                        "The columns of {} have not been read",
                        table.name
                    )
                })?;
                let mut included = 0;
                for field in &schema.columns {
                    if field.extra.split_whitespace().any(|p| {
                        p.eq_ignore_ascii_case("HIDDEN") || p.eq_ignore_ascii_case("INVISIBLE")
                    }) {
                        continue;
                    }
                    let name = quote_identifier(&self.kind, &field.name);
                    let field = if star.relation.is_some() && fields.is_empty() {
                        name
                    } else {
                        format!("{}.{name}", table.qualifier)
                    };
                    fields.push(field);
                    included += 1;
                }
                ensure!(
                    included > 0,
                    tf!(
                        "{} 没有可展开的列",
                        "{} has no columns to expand",
                        table.name
                    )
                );
            }
            result.replace_range(star.bytes.clone(), &fields.join(", "));
        }
        ensure!(
            result.len() <= 2 * 1024 * 1024,
            tr("展开结果过长，请减少通配符")
        );
        read(&result, &self.kind).context(tr("无法验证展开后的 SQL"))?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db::DatabaseDriver, engine::sqlite::driver::SqliteDriver};

    #[tokio::test]
    async fn caret_ranges_fix_alias_in_exact_scope_and_expand_projection_only() -> Result<()> {
        let db = SqliteDriver::open(":memory:")?;
        db.execute_sql(
            "CREATE TABLE t(id INTEGER PRIMARY KEY, \"中文 列\" TEXT); CREATE TABLE users(id \
             INTEGER, name TEXT);INSERT INTO t VALUES(5,'中文');INSERT INTO users VALUES(5,'张三')",
        )
        .await?;
        let sql = "SELECT o.*, u.name, 'o.id' AS raw_text, 2 * 8 AS product, count(*) as n FROM \
                   main.t AS o /* o.id */ JOIN users u ON o.id = u.id WHERE o.id = 5";
        let query = Query::analyze(sql.into(), &Db::Sqlite)?;
        assert_eq!(query.tables.len(), 2);
        assert_eq!(query.wildcard_count(), 1);
        assert_eq!(query.tables[0].references.len(), 3);
        assert!(query.tables[0].at(sql.find("o.*").unwrap()));
        assert_eq!(query.tables[0].source(&Db::Sqlite, "main")?, "t");
        let renamed = query.rename(0, "订单\"表")?;
        assert!(renamed.contains("AS \"订单\"\"表\" /* o.id */"));
        assert!(renamed.contains("WHERE \"订单\"\"表\".id"));
        assert!(renamed.contains("'o.id' AS"));
        assert!(query.rename(0, "u").is_err());
        let schema = db.describe_table("main", "t").await?;
        let expanded = query.expand(&BTreeMap::from([(0, schema)]))?;
        assert!(expanded.starts_with("SELECT o.\"id\", o.\"中文 列\", u.name"));
        let rows = db.execute_sql(sql).await?.remove(0);
        for sql in [expanded, renamed, minify(sql, &Db::Sqlite)?] {
            let result = db.execute_sql(&sql).await?.remove(0);
            assert_eq!(result.rows, rows.rows);
            assert_eq!(result.columns.len(), rows.columns.len());
        }
        Ok(())
    }
    #[test]
    fn nested_or_shadowed_names_are_not_changed() {
        let pg = &Db::Postgres;
        for sql in [
            "select a.id from x a where exists(select 1 from y a)",
            "select * from x a join x a on a.id=a.id",
            "WITH q AS (select 3) SELECT * from q",
        ] {
            assert!(Query::analyze(sql.into(), pg).is_err());
        }
        assert!(
            Query::analyze("SELECT a FROM x a".into(), pg)
                .unwrap()
                .rename(0, "new")
                .is_err()
        );
        let sql = "SELECT '🚗', \"人\".id, \"人\".* FROM public.users \"人\"";
        let q = Query::analyze(sql.into(), pg).unwrap();
        assert_eq!(
            q.rename(0, "x").unwrap(),
            "SELECT '🚗', \"x\".id, \"x\".* FROM public.users \"x\""
        );
        assert!(q.tables[0].source(pg, "other").is_err());
    }

    #[test]
    fn test_should_extract_cte_and_qualify_unambiguous_columns() -> Result<()> {
        let pg = &Db::Postgres;
        let q = Query::analyze(
            "SELECT id, email, total FROM users u JOIN orders o ON o.user_id = id".into(),
            pg,
        )?;
        let col = |name: &str| crate::db::schema::TableColumn {
            name: name.into(),
            data_type: "text".into(),
            nullable: true,
            default_value: None,
            primary_key: false,
            extra: String::new(),
            comment: None,
        };
        let schemas = BTreeMap::from([
            (
                0,
                TableSchema {
                    name: "users".into(),
                    columns: vec![col("id"), col("email")],
                    indexes: vec![],
                    foreign_keys: vec![],
                    ddl: String::new(),
                },
            ),
            (
                1,
                TableSchema {
                    name: "orders".into(),
                    columns: vec![col("id"), col("user_id"), col("total")],
                    indexes: vec![],
                    foreign_keys: vec![],
                    ddl: String::new(),
                },
            ),
        ]);
        let qualified = q.qualify_columns(&schemas)?;
        // `id` is ambiguous across users & orders, so it stays unqualified.
        assert_eq!(
            qualified,
            "SELECT id, u.email, o.total FROM users u JOIN orders o ON o.user_id = id"
        );
        let cte = q.extract_to_cte("joined_orders")?;
        assert!(cte.starts_with("WITH \"joined_orders\" AS ("));
        assert!(cte.ends_with(")\nSELECT * FROM \"joined_orders\";"));
        assert!(q.extract_to_cte("users").is_err());
        Ok(())
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "Requires a disposable Docker relational database"]
async fn live_sql_editing_equivalence() -> Result<()> {
    use crate::{config::connection::DatabaseKind, studio::checks::named};

    let db = crate::studio::checks::scratch("TABULA_TEST_STUDIO_URI").await?;
    db.driver
        .execute_object_sql(&named(
            &db.kind,
            "CREATE TABLE qa_items (id INTEGER PRIMARY KEY, title VARCHAR(50), amount \
             DECIMAL(12,2))",
        ))
        .await?;
    db.driver
        .execute_object_sql(&named(
            &db.kind,
            "INSERT INTO qa_items VALUES (1,'香港  订单',15.20),(2,'O''Connor',60.00)",
        ))
        .await?;
    // Oracle does not accept AS in front of a table alias.
    let sql = if db.kind == DatabaseKind::Oracle {
        "SELECT  q.*,  q.\"amount\" * 2 AS gross, 'q.title' AS literal_text \n FROM \"qa_items\"  \
         q /* 保留原注释 */\n   WHERE q.\"id\" > 0 ORDER BY q.\"id\""
    } else {
        "SELECT  q.*,  q.amount * 2 AS gross, 'q.title' AS literal_text \n FROM qa_items AS q /* \
         保留原注释 */\n   WHERE q.id > 0 ORDER BY q.id"
    };
    let query = Query::analyze(sql.into(), &db.kind)?;
    let schema = db.schema("qa_items").await?;
    let rows = db.rows(sql).await?;
    assert_eq!(rows.rows.len(), 2);
    for modified in [
        query.rename(0, "新表")?,
        query.expand(&BTreeMap::from([(0, schema)]))?,
        minify(sql, &db.kind)?,
    ] {
        let result = db.rows(&modified).await?;
        assert_eq!(rows.rows, result.rows);
        assert!(
            rows.columns
                .iter()
                .map(|c| &c.name)
                .eq(result.columns.iter().map(|c| &c.name))
        );
    }
    if db.kind.is_mysql_family() {
        let sql = "SELECT 2  /*! + 3 */  AS n, '/*! */' AS markers,  6 - - 1 AS seven";
        assert_eq!(
            db.rows(sql).await?.rows,
            db.rows(&minify(sql, &db.kind)?).await?.rows
        );
    } else if db.kind == DatabaseKind::Oracle {
        let sql =
            "SELECT /*+ FULL(d) */  q'[it's;   /* */]' AS raw_text,  6 - - 1 AS seven  FROM dual d";
        let small = minify(sql, &db.kind)?;
        assert!(small.contains("/*+ FULL(d) */"), "{small}");
        assert_eq!(db.rows(sql).await?.rows, db.rows(&small).await?.rows);
    } else if db.kind == DatabaseKind::SqlServer {
        let sql = "SELECT  N'it''s;  /* */' AS [raw  text],  6 - - 1 AS seven  -- note\n";
        assert_eq!(
            db.rows(sql).await?.rows,
            db.rows(&minify(sql, &db.kind)?).await?.rows
        );
    } else {
        let sql = "SELECT  'one'\n  'two' as merged, $tag$1;   /* */$tag$ AS raw_text";
        assert_eq!(
            db.rows(sql).await?.rows,
            db.rows(&minify(sql, &db.kind)?).await?.rows
        );
    }
    db.driver
        .execute_object_sql(&named(&db.kind, "DROP TABLE qa_items"))
        .await?;
    Ok(())
}
