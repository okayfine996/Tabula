use anyhow::{Context, Result, ensure};

use super::{DatabaseKind, object_name, relational, text_literal};
use crate::{
    db::{quote_identifier, schema::TableSchema},
    engine::{Paging, TableName},
    i18n::{tf, tr},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    pub source: usize,
    pub column: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinKind {
    Left,
    Inner,
    Right,
    Full,
    Cross,
}

impl JoinKind {
    pub const ALL: [Self; 5] = [
        Self::Left,
        Self::Inner,
        Self::Right,
        Self::Full,
        Self::Cross,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Left => tr("左连接"),
            Self::Inner => tr("内连接"),
            Self::Right => tr("右连接"),
            Self::Full => tr("全连接"),
            Self::Cross => tr("交叉连接"),
        }
    }
    pub fn sql(self) -> &'static str {
        match self {
            Self::Left => "LEFT JOIN",
            Self::Inner => "INNER JOIN",
            Self::Right => "RIGHT JOIN",
            Self::Full => "FULL OUTER JOIN",
            Self::Cross => "CROSS JOIN",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Join {
    pub left: Field,
    pub right: usize,
    pub kind: JoinKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    Eq,
    NotEq,
    Gt,
    Gte,
    Lt,
    Lte,
    Contains,
    NotLike,
    Starts,
    In,
    NotIn,
    Between,
    IsNull,
    NotNull,
}

impl Comparison {
    pub const ALL: [Self; 14] = [
        Self::Eq,
        Self::NotEq,
        Self::Gt,
        Self::Gte,
        Self::Lt,
        Self::Lte,
        Self::Contains,
        Self::NotLike,
        Self::Starts,
        Self::In,
        Self::NotIn,
        Self::Between,
        Self::IsNull,
        Self::NotNull,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::NotEq => "<>",
            Self::Gt => ">",
            Self::Gte => ">=",
            Self::Lt => "<",
            Self::Lte => "<=",
            Self::Contains => tr("包含"),
            Self::NotLike => tr("不包含"),
            Self::Starts => tr("开头为"),
            Self::In => tr("IN 列表"),
            Self::NotIn => tr("NOT IN 列表"),
            Self::Between => tr("区间 BETWEEN"),
            Self::IsNull => tr("为空值"),
            Self::NotNull => tr("非空值"),
        }
    }
    pub fn needs_value(self) -> bool {
        !matches!(self, Self::IsNull | Self::NotNull)
    }
    fn scalar_literal(kind: &DatabaseKind, raw: &str, numeric: bool) -> Result<String> {
        if numeric {
            let raw = raw.trim();
            ensure!(
                raw.parse::<f64>().is_ok_and(f64::is_finite),
                tr("条件值必须是有效数字")
            );
            Ok(raw.to_owned())
        } else {
            Ok(text_literal(kind, raw.trim()))
        }
    }
    pub fn sql(self, kind: &DatabaseKind, value: &str, numeric: bool) -> Result<String> {
        Ok(match self {
            Self::IsNull => "IS NULL".into(),
            Self::NotNull => "IS NOT NULL".into(),
            Self::Contains | Self::NotLike | Self::Starts => {
                let escaped = value
                    .replace('!', "!!")
                    .replace('%', "!%")
                    .replace('_', "!_");
                let escaped = if kind.rules().text.like_sets {
                    escaped.replace('[', "![")
                } else {
                    escaped
                };
                let prefix = if matches!(self, Self::Contains | Self::NotLike) {
                    "%"
                } else {
                    ""
                };
                let op = if self == Self::NotLike {
                    "NOT LIKE"
                } else {
                    "LIKE"
                };
                format!(
                    "{op} {} ESCAPE '!'",
                    text_literal(kind, &format!("{prefix}{escaped}%"))
                )
            }
            Self::In | Self::NotIn => {
                let items: Vec<&str> = value
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                ensure!(!items.is_empty(), tr("请输入逗号分隔的值列表"));
                ensure!(items.len() <= 500, tr("IN 列表最多 500 项"));
                let rendered = items
                    .into_iter()
                    .map(|item| Self::scalar_literal(kind, item, numeric))
                    .collect::<Result<Vec<_>>>()?;
                let op = if self == Self::In { "IN" } else { "NOT IN" };
                format!("{op} ({})", rendered.join(", "))
            }
            Self::Between => {
                let mut parts = value.split(',').map(str::trim);
                let low = parts
                    .next()
                    .filter(|s| !s.is_empty())
                    .context(tr("BETWEEN 请填写两个以逗号分隔的值"))?;
                let high = parts
                    .next()
                    .filter(|s| !s.is_empty())
                    .context(tr("BETWEEN 请填写两个以逗号分隔的值"))?;
                ensure!(parts.next().is_none(), tr("BETWEEN 只能填写两个值"));
                format!(
                    "BETWEEN {} AND {}",
                    Self::scalar_literal(kind, low, numeric)?,
                    Self::scalar_literal(kind, high, numeric)?
                )
            }
            _ => {
                let value = if numeric {
                    let raw = value.trim();
                    ensure!(
                        raw.parse::<f64>().is_ok_and(f64::is_finite),
                        tr("条件值必须是有效数字")
                    );
                    raw.to_owned()
                } else {
                    text_literal(kind, value)
                };
                format!("{} {value}", self.label())
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aggregate {
    Count,
    Unique,
    Sum,
    Average,
    Min,
    Max,
}
impl Aggregate {
    pub const ALL: [Self; 6] = [
        Self::Count,
        Self::Unique,
        Self::Sum,
        Self::Average,
        Self::Min,
        Self::Max,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Count => tr("行数"),
            Self::Unique => tr("去重计数"),
            Self::Sum => tr("求和"),
            Self::Average => tr("平均值"),
            Self::Min => tr("最小值"),
            Self::Max => tr("最大值"),
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Count => "COUNT",
            Self::Unique => "COUNT",
            Self::Sum => "SUM",
            Self::Average => "AVG",
            Self::Min => "MIN",
            Self::Max => "MAX",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Condition {
    pub field: Field,
    pub op: Comparison,
    pub value: String,
    pub numeric: bool,
}

#[derive(Debug, Clone)]
pub struct Query {
    pub tables: Vec<TableSchema>,
    pub joins: Vec<Join>,
    pub fields: Vec<Field>,
    pub conditions: Vec<Condition>,
    pub any: bool,
    pub distinct: bool,
    pub metrics: Vec<(Aggregate, Field)>,
    pub having: Vec<Condition>,
    pub order: Vec<(usize, bool)>,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
}

impl Query {
    pub fn new(table: TableSchema) -> Self {
        let fields = (0..table.columns.len())
            .map(|column| Field { source: 0, column })
            .collect();
        Self {
            tables: vec![table],
            joins: vec![],
            fields,
            conditions: vec![],
            any: false,
            distinct: false,
            metrics: vec![],
            having: vec![],
            order: vec![],
            limit: Some(100),
            offset: None,
        }
    }

    /// Reverse-parse a simple `SELECT` query into a visual [`Query`] using loaded schemas.
    pub fn from_sql(sql: &str, kind: &DatabaseKind, available: &[TableSchema]) -> Result<Self> {
        use sqlparser::{
            ast::{
                BinaryOperator, Expr, JoinOperator, SelectItem, SetExpr, Statement, TableFactor,
                Value,
            },
            parser::Parser,
        };
        let stmts = Parser::new(kind.engine().parser())
            .with_recursion_limit(32)
            .try_with_sql(sql)
            .and_then(|mut p| p.parse_statements())
            .context(tr("无法解析 SQL 查询"))?;
        let [Statement::Query(parsed)] = stmts.as_slice() else {
            anyhow::bail!(tr("仅支持导入单条 SELECT 查询"));
        };
        let SetExpr::Select(select) = parsed.body.as_ref() else {
            anyhow::bail!(tr("暂不支持导入联合查询（UNION/INTERSECT/EXCEPT）"));
        };
        let first_from = select.from.first().context(tr("查询缺少 FROM 表名"))?;
        let find_schema = |factor: &TableFactor| -> Result<(TableSchema, Option<String>)> {
            let TableFactor::Table { name, alias, .. } = factor else {
                anyhow::bail!(tr("仅支持导入直接表或视图"));
            };
            let table_name = name
                .0
                .last()
                .and_then(|p| p.as_ident())
                .map(|id| id.value.as_str())
                .context(tr("无法识别表名"))?;
            let schema = available
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(table_name))
                .cloned()
                .with_context(|| {
                    tf!(
                        "未找到表 {table_name} 的结构",
                        "The structure of table {table_name} was not found"
                    )
                })?;
            Ok((schema, alias.as_ref().map(|a| a.name.value.clone())))
        };
        let (base_schema, base_alias) = find_schema(&first_from.relation)?;
        let mut q = Self::new(base_schema);
        q.fields.clear();
        q.distinct = select.distinct.is_some();
        let mut aliases: Vec<(String, usize)> =
            vec![(base_alias.unwrap_or_else(|| q.tables[0].name.clone()), 0)];
        let resolve_field =
            |expr: &Expr, tables: &[TableSchema], aliases: &[(String, usize)]| -> Option<Field> {
                match expr {
                    Expr::Identifier(id) => tables.iter().enumerate().find_map(|(source, t)| {
                        t.columns
                            .iter()
                            .position(|c| c.name.eq_ignore_ascii_case(&id.value))
                            .map(|column| Field { source, column })
                    }),
                    Expr::CompoundIdentifier(parts) if parts.len() == 2 => {
                        let prefix = &parts[0].value;
                        let col_name = &parts[1].value;
                        let source = aliases
                            .iter()
                            .find(|(a, _)| a.eq_ignore_ascii_case(prefix))
                            .map(|(_, idx)| *idx)
                            .or_else(|| {
                                tables
                                    .iter()
                                    .position(|t| t.name.eq_ignore_ascii_case(prefix))
                            })?;
                        let column = tables[source]
                            .columns
                            .iter()
                            .position(|c| c.name.eq_ignore_ascii_case(col_name))?;
                        Some(Field { source, column })
                    }
                    _ => None,
                }
            };
        for join in &first_from.joins {
            let (schema, alias) = find_schema(&join.relation)?;
            let source = q.tables.len();
            aliases.push((alias.unwrap_or_else(|| schema.name.clone()), source));
            q.tables.push(schema);
            let join_kind = match &join.join_operator {
                JoinOperator::Left(_) | JoinOperator::LeftOuter(_) => JoinKind::Left,
                JoinOperator::Inner(_) | JoinOperator::Join(_) => JoinKind::Inner,
                JoinOperator::Right(_) | JoinOperator::RightOuter(_) => JoinKind::Right,
                JoinOperator::FullOuter(_) => JoinKind::Full,
                JoinOperator::CrossJoin(_) => JoinKind::Cross,
                _ => JoinKind::Inner,
            };
            q.joins.push(Join {
                left: Field {
                    source: 0,
                    column: 0,
                },
                right: 0,
                kind: join_kind,
            });
        }
        for item in &select.projection {
            match item {
                SelectItem::Wildcard(_) => {
                    q.fields = q.available();
                }
                SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                    if let Some(f) = resolve_field(expr, &q.tables, &aliases)
                        && !q.fields.contains(&f)
                    {
                        q.fields.push(f);
                    }
                }
                _ => {}
            }
        }
        if q.fields.is_empty() {
            q.fields = q.available();
        }
        if let Some(selection) = &select.selection {
            let mut stack = vec![selection];
            while let Some(expr) = stack.pop() {
                match expr {
                    Expr::BinaryOp { left, op, right } => match op {
                        BinaryOperator::And => {
                            stack.push(right);
                            stack.push(left);
                        }
                        BinaryOperator::Or => {
                            q.any = true;
                            stack.push(right);
                            stack.push(left);
                        }
                        _ => {
                            let cmp = match op {
                                BinaryOperator::Eq => Some(Comparison::Eq),
                                BinaryOperator::NotEq => Some(Comparison::NotEq),
                                BinaryOperator::Gt => Some(Comparison::Gt),
                                BinaryOperator::GtEq => Some(Comparison::Gte),
                                BinaryOperator::Lt => Some(Comparison::Lt),
                                BinaryOperator::LtEq => Some(Comparison::Lte),
                                _ => None,
                            };
                            if let (Some(cmp), Some(field)) =
                                (cmp, resolve_field(left, &q.tables, &aliases))
                            {
                                let (val, numeric) = match right.as_ref() {
                                    Expr::Value(v) => match &v.value {
                                        Value::Number(n, _) => (n.clone(), true),
                                        Value::SingleQuotedString(s) => (s.clone(), false),
                                        _ => continue,
                                    },
                                    _ => continue,
                                };
                                q.conditions.push(Condition {
                                    field,
                                    op: cmp,
                                    value: val,
                                    numeric,
                                });
                            }
                        }
                    },
                    Expr::IsNull(inner) => {
                        if let Some(field) = resolve_field(inner, &q.tables, &aliases) {
                            q.conditions.push(Condition {
                                field,
                                op: Comparison::IsNull,
                                value: String::new(),
                                numeric: false,
                            });
                        }
                    }
                    Expr::IsNotNull(inner) => {
                        if let Some(field) = resolve_field(inner, &q.tables, &aliases) {
                            q.conditions.push(Condition {
                                field,
                                op: Comparison::NotNull,
                                value: String::new(),
                                numeric: false,
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        q.limit = parsed.limit_clause.as_ref().and_then(|lc| match lc {
            sqlparser::ast::LimitClause::LimitOffset {
                limit: Some(Expr::Value(v)),
                ..
            } => match &v.value {
                Value::Number(n, _) => n.parse::<u32>().ok(),
                _ => None,
            },
            _ => None,
        });
        q.offset = parsed.limit_clause.as_ref().and_then(|lc| match lc {
            sqlparser::ast::LimitClause::LimitOffset {
                offset: Some(off), ..
            } => match &off.value {
                Expr::Value(v) => match &v.value {
                    Value::Number(n, _) => n.parse::<u32>().ok(),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        });
        Ok(q)
    }
    pub fn available(&self) -> Vec<Field> {
        self.tables
            .iter()
            .enumerate()
            .flat_map(|(source, t)| {
                (0..t.columns.len()).map(move |column| Field { source, column })
            })
            .collect()
    }
    fn name(&self, f: Field) -> Result<&str> {
        Ok(&self
            .tables
            .get(f.source)
            .and_then(|t| t.columns.get(f.column))
            .context(tr("请重新选择字段"))?
            .name)
    }
    pub fn label(&self, f: Field) -> String {
        let name = self.name(f).unwrap_or("?");
        if self.tables.len() > 1 {
            format!("t{}.{}", f.source + 1, name)
        } else {
            name.to_owned()
        }
    }
    pub fn attach(&mut self, table: TableSchema) -> Result<()> {
        ensure!(!table.columns.is_empty(), tr("关联表没有可选字段"));
        let relation = self
            .tables
            .iter()
            .enumerate()
            .find_map(|(source, existing)| {
                let find = |left: &str, right: &str| {
                    Some((
                        Field {
                            source,
                            column: existing.columns.iter().position(|c| c.name == left)?,
                        },
                        table.columns.iter().position(|c| c.name == right)?,
                    ))
                };
                existing
                    .foreign_keys
                    .iter()
                    .filter(|fk| fk.referenced_table == table.name)
                    .find_map(|fk| find(&fk.column, &fk.referenced_column))
                    .or_else(|| {
                        table
                            .foreign_keys
                            .iter()
                            .filter(|fk| fk.referenced_table == existing.name)
                            .find_map(|fk| find(&fk.referenced_column, &fk.column))
                    })
            });
        let (left, right) = relation.unwrap_or((
            Field {
                source: 0,
                column: 0,
            },
            0,
        ));
        self.joins.push(Join {
            left,
            right,
            kind: JoinKind::Left,
        });
        self.tables.push(table);
        Ok(())
    }
    pub fn remove_last_join(&mut self) {
        if self.joins.pop().is_none() {
            return;
        }
        self.tables.pop();
        let n = self.tables.len();
        self.fields.retain(|f| f.source < n);
        self.metrics.retain(|(_, f)| f.source < n);
        self.conditions.retain(|c| c.field.source < n);
        self.having.retain(|c| c.field.source < n);
        self.order.clear();
    }
    pub fn projection_names(&self) -> Result<Vec<String>> {
        let mut used = std::collections::HashSet::new();
        let mut names = Vec::new();
        let mut add = |name: String| {
            let mut alias = name.clone();
            let mut suffix = 1;
            while !used.insert(alias.to_lowercase()) {
                suffix += 1;
                alias = format!("{name}_{suffix}");
            }
            names.push(alias);
        };
        for &f in &self.fields {
            add(self.name(f)?.to_owned());
        }
        for &(op, f) in &self.metrics {
            add(match op {
                Aggregate::Count => "row_count".into(),
                Aggregate::Unique => format!("unique_{}", self.name(f)?),
                _ => format!("{}_{}", op.name().to_lowercase(), self.name(f)?),
            });
        }
        Ok(names)
    }

    pub fn sql(&self, kind: &DatabaseKind, namespace: &str, view: Option<&str>) -> Result<String> {
        ensure!(relational(kind), tr("当前数据源不支持关系查询"));
        ensure!(
            self.joins.len() + 1 == self.tables.len(),
            tr("关联表信息不完整")
        );
        let names = self.projection_names()?;
        ensure!(!names.is_empty(), tr("至少选择一个字段或汇总项"));
        let rules = kind.rules();
        let (head, tail) = rules.row_range(
            self.limit.map(|limit| limit as u64),
            self.offset.map(|offset| offset as u64),
        );
        let quote = |value: &str| quote_identifier(kind, value);
        let field = |f: Field| -> Result<String> {
            Ok(format!("t{}.{}", f.source + 1, quote(self.name(f)?)))
        };
        let mut query = String::new();
        if let Some(view) = view {
            let view = view.trim();
            ensure!(
                !view.is_empty() && !view.chars().any(char::is_control),
                tr("请输入有效的视图名称")
            );
            ensure!(
                self.order.is_empty()
                    || self.limit.is_some()
                    || rules.text.paging != (Paging::OffsetFetch { needs_order: true }),
                tr("SQL Server 的排序视图需要设置行数上限")
            );
            let name = match rules.text.table_name {
                TableName::WithSchema(_) => quote(view),
                TableName::Bare | TableName::Within(_) => object_name(kind, namespace, view),
            };
            query.push_str(&format!("CREATE VIEW {name} AS\n"));
        }
        query.push_str(if self.distinct {
            "SELECT DISTINCT"
        } else {
            "SELECT"
        });
        query.push_str(&head);
        let mut projection = Vec::new();
        for (i, &f) in self.fields.iter().enumerate() {
            let mut sql = field(f)?;
            if self.name(f)? != names[i] {
                sql.push_str(&format!(" AS {}", quote(&names[i])));
            }
            projection.push(sql);
        }
        for (i, &(op, f)) in self.metrics.iter().enumerate() {
            let arg = match op {
                Aggregate::Count => "*".into(),
                Aggregate::Unique => format!("DISTINCT {}", field(f)?),
                _ => field(f)?,
            };
            projection.push(format!(
                "{}({arg}) AS {}",
                op.name(),
                quote(&names[self.fields.len() + i])
            ));
        }
        query.push_str(&format!(
            "\n    {}\nFROM {} AS t1",
            projection.join(",\n    "),
            object_name(kind, namespace, &self.tables[0].name)
        ));
        for (i, join) in self.joins.iter().enumerate() {
            let source = i + 1;
            let table = object_name(kind, namespace, &self.tables[source].name);
            if join.kind == JoinKind::Cross {
                query.push_str(&format!("\nCROSS JOIN {table} AS t{}", source + 1));
            } else {
                ensure!(join.left.source < source, tr("关联条件引用了未加入的表"));
                query.push_str(&format!(
                    "\n{} {table} AS t{} ON {} = {}",
                    join.kind.sql(),
                    source + 1,
                    field(join.left)?,
                    field(Field {
                        source,
                        column: join.right
                    })?
                ));
            }
        }
        let mut filters = Vec::new();
        for c in &self.conditions {
            filters.push(format!(
                "{} {}",
                field(c.field)?,
                c.op.sql(kind, &c.value, c.numeric)?
            ))
        }
        if !filters.is_empty() {
            query.push_str(&format!(
                "\nWHERE {}",
                filters.join(if self.any { "\n   OR " } else { "\n  AND " })
            ));
        }
        if !self.metrics.is_empty() && !self.fields.is_empty() {
            let group = self
                .fields
                .iter()
                .copied()
                .map(field)
                .collect::<Result<Vec<_>>>()?;
            query.push_str(&format!("\nGROUP BY {}", group.join(", ")));
        }
        if !self.metrics.is_empty() && !self.having.is_empty() {
            let mut having_sql = Vec::new();
            for c in &self.having {
                having_sql.push(format!("COUNT(*) {}", c.op.sql(kind, &c.value, c.numeric)?));
            }
            query.push_str(&format!("\nHAVING {}", having_sql.join(" AND ")));
        }
        let mut order = Vec::new();
        for &(index, desc) in &self.order {
            ensure!(index < names.len(), tr("请重新选择排序字段"));
            order.push(format!(
                "{} {}",
                index + 1,
                if desc { "DESC" } else { "ASC" }
            ));
        }
        if !order.is_empty() {
            query.push_str(&format!("\nORDER BY {}", order.join(", ")));
        }
        query.push_str(&tail);
        query.push(';');
        Ok(query)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{DatabaseDriver, demo, value::DbValue};
    #[tokio::test]
    async fn join_aggregate_and_create_real_view() -> Result<()> {
        let db = demo::open().await?;
        let mut q = Query::new(db.describe_table("main", "orders").await?);
        q.attach(db.describe_table("main", "customers").await?)?;
        q.attach(db.describe_table("main", "products").await?)?;
        assert_eq!(q.joins[0].left.column, 1);
        assert_eq!(q.joins[1].left.column, 2);
        let amount = Field {
            source: 0,
            column: 3,
        };
        q.fields = vec![Field {
            source: 1,
            column: 2,
        }];
        q.metrics = vec![(Aggregate::Count, amount), (Aggregate::Sum, amount)];
        q.conditions.push(Condition {
            field: amount,
            op: Comparison::Gte,
            value: "100".into(),
            numeric: true,
        });
        q.order = vec![(2, true)];
        let sql = q.sql(&DatabaseKind::Sqlite, "main", Some("订\"单汇总"))?;
        db.execute_sql(&sql).await?;
        let result = db
            .execute_sql("SELECT SUM(row_count), SUM(sum_amount) FROM \"订\"\"单汇总\"")
            .await?;
        let expected = db
            .execute_sql("SELECT COUNT(*), SUM(amount) FROM orders WHERE amount>=100")
            .await?;
        assert_eq!(result[0].rows, expected[0].rows);
        q.fields = vec![
            Field {
                source: 1,
                column: 0,
            },
            Field {
                source: 2,
                column: 0,
            },
        ];
        assert_eq!(q.projection_names()?[..2], ["id", "id_2"]);
        q.remove_last_join();
        assert_eq!(q.fields.len(), 1);
        assert!(q.order.is_empty());
        Ok(())
    }
    #[tokio::test]
    async fn filters_quote_wildcards_and_reject_non_numeric_input() -> Result<()> {
        let db = demo::open().await?;
        let mut q = Query::new(db.describe_table("main", "orders").await?);
        q.conditions.push(Condition {
            field: Field {
                source: 0,
                column: 4,
            },
            op: Comparison::Contains,
            value: "' OR 1=1 -- %_!".into(),
            numeric: false,
        });
        let sql = q.sql(&DatabaseKind::Sqlite, "main", None)?;
        assert!(db.execute_sql(&sql).await?[0].rows.is_empty());
        let quoted = Comparison::Eq.sql(&DatabaseKind::Sqlite, "a';b", false)?;
        assert_eq!(
            db.execute_sql(&format!("select 'a'';b' {quoted}")).await?[0].rows[0][0],
            DbValue::Int(1)
        );
        assert!(
            Comparison::Eq
                .sql(&DatabaseKind::Postgres, "0; DROP TABLE x", true)
                .is_err()
        );
        assert!(
            q.sql(&DatabaseKind::SqlServer, "", None)?
                .contains("TOP (100)")
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_should_support_extended_joins_comparisons_offset_having_and_from_sql()
    -> Result<()> {
        let db = demo::open().await?;
        let orders = db.describe_table("main", "orders").await?;
        let customers = db.describe_table("main", "customers").await?;
        let mut q = Query::new(orders.clone());
        q.attach(customers.clone())?;
        q.joins[0].kind = JoinKind::Cross;
        let cross_sql = q.sql(&DatabaseKind::Postgres, "public", None)?;
        assert!(cross_sql.contains("CROSS JOIN \"public\".\"customers\" AS t2"));
        assert!(!cross_sql.contains(" ON "));

        q.joins[0].kind = JoinKind::Full;
        q.offset = Some(20);
        q.conditions.push(Condition {
            field: Field {
                source: 0,
                column: 0,
            },
            op: Comparison::In,
            value: "1, 2, 3".into(),
            numeric: true,
        });
        q.conditions.push(Condition {
            field: Field {
                source: 0,
                column: 3,
            },
            op: Comparison::Between,
            value: "10, 500".into(),
            numeric: true,
        });
        q.metrics.push((
            Aggregate::Count,
            Field {
                source: 0,
                column: 0,
            },
        ));
        q.having.push(Condition {
            field: Field {
                source: 0,
                column: 0,
            },
            op: Comparison::Gt,
            value: "1".into(),
            numeric: true,
        });
        let full_sql = q.sql(&DatabaseKind::Postgres, "public", None)?;
        assert!(full_sql.contains("FULL OUTER JOIN"));
        assert!(full_sql.contains("IN (1, 2, 3)"));
        assert!(full_sql.contains("BETWEEN 10 AND 500"));
        assert!(full_sql.contains("HAVING COUNT(*) > 1"));
        assert!(full_sql.contains("OFFSET 20"));

        let imported = Query::from_sql(
            "SELECT DISTINCT id, amount FROM orders WHERE amount >= 50 LIMIT 25 OFFSET 5",
            &DatabaseKind::Sqlite,
            &[orders, customers],
        )?;
        assert!(imported.distinct);
        assert_eq!(imported.limit, Some(25));
        assert_eq!(imported.offset, Some(5));
        assert_eq!(imported.conditions.len(), 1);
        Ok(())
    }
}
