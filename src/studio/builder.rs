use anyhow::{Context, Result, ensure};

use super::{DatabaseKind, object_name, relational, text_literal};
use crate::db::{quote_identifier, schema::TableSchema};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    pub source: usize,
    pub column: usize,
}

#[derive(Debug, Clone)]
pub struct Join {
    pub left: Field,
    pub right: usize,
    pub outer: bool,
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
    Starts,
    IsNull,
    NotNull,
}

impl Comparison {
    pub const ALL: [Self; 10] = [
        Self::Eq,
        Self::NotEq,
        Self::Gt,
        Self::Gte,
        Self::Lt,
        Self::Lte,
        Self::Contains,
        Self::Starts,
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
            Self::Contains => "包含",
            Self::Starts => "开头为",
            Self::IsNull => "为空值",
            Self::NotNull => "非空值",
        }
    }
    pub fn needs_value(self) -> bool {
        !matches!(self, Self::IsNull | Self::NotNull)
    }
    pub fn sql(self, kind: &DatabaseKind, value: &str, numeric: bool) -> Result<String> {
        Ok(match self {
            Self::IsNull => "IS NULL".into(),
            Self::NotNull => "IS NOT NULL".into(),
            Self::Contains | Self::Starts => {
                let escaped = value
                    .replace('!', "!!")
                    .replace('%', "!%")
                    .replace('_', "!_");
                let escaped = if *kind == DatabaseKind::SqlServer {
                    escaped.replace('[', "![")
                } else {
                    escaped
                };
                let prefix = if self == Self::Contains { "%" } else { "" };
                format!(
                    "LIKE {} ESCAPE '!'",
                    text_literal(kind, &format!("{prefix}{escaped}%"))
                )
            }
            _ => {
                let value = if numeric {
                    let raw = value.trim();
                    ensure!(
                        raw.parse::<f64>().is_ok_and(f64::is_finite),
                        "条件值必须是有效数字"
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
            Self::Count => "行数",
            Self::Unique => "去重计数",
            Self::Sum => "求和",
            Self::Average => "平均值",
            Self::Min => "最小值",
            Self::Max => "最大值",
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
    pub order: Vec<(usize, bool)>,
    pub limit: Option<u32>,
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
            order: vec![],
            limit: Some(100),
        }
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
            .context("请重新选择字段")?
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
        ensure!(!table.columns.is_empty(), "关联表没有可选字段");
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
            outer: true,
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
        ensure!(relational(kind), "当前数据源不支持关系查询");
        ensure!(
            self.joins.len() + 1 == self.tables.len(),
            "关联表信息不完整"
        );
        let names = self.projection_names()?;
        ensure!(!names.is_empty(), "至少选择一个字段或汇总项");
        let quote = |value: &str| quote_identifier(kind, value);
        let field = |f: Field| -> Result<String> {
            Ok(format!("t{}.{}", f.source + 1, quote(self.name(f)?)))
        };
        let mut query = String::new();
        if let Some(view) = view {
            let view = view.trim();
            ensure!(
                !view.is_empty() && !view.chars().any(char::is_control),
                "请输入有效的视图名称"
            );
            ensure!(
                self.order.is_empty() || self.limit.is_some() || *kind != DatabaseKind::SqlServer,
                "SQL Server 的排序视图需要设置行数上限"
            );
            let name = if *kind == DatabaseKind::SqlServer {
                quote(view)
            } else {
                object_name(kind, namespace, view)
            };
            query.push_str(&format!("CREATE VIEW {name} AS\n"));
        }
        query.push_str(if self.distinct {
            "SELECT DISTINCT"
        } else {
            "SELECT"
        });
        if let Some(limit) = self.limit
            && *kind == DatabaseKind::SqlServer
        {
            query.push_str(&format!(" TOP ({limit})"));
        }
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
            ensure!(join.left.source < source, "关联条件引用了未加入的表");
            let operator = if join.outer { "LEFT" } else { "INNER" };
            let table = object_name(kind, namespace, &self.tables[source].name);
            query.push_str(&format!(
                "\n{operator} JOIN {table} AS t{} ON {} = {}",
                source + 1,
                field(join.left)?,
                field(Field {
                    source,
                    column: join.right
                })?
            ));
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
        let mut order = Vec::new();
        for &(index, desc) in &self.order {
            ensure!(index < names.len(), "请重新选择排序字段");
            order.push(format!(
                "{} {}",
                index + 1,
                if desc { "DESC" } else { "ASC" }
            ));
        }
        if !order.is_empty() {
            query.push_str(&format!("\nORDER BY {}", order.join(", ")));
        }
        if let Some(limit) = self.limit
            && *kind != DatabaseKind::SqlServer
        {
            query.push_str(&format!("\nLIMIT {limit}"));
        }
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
}
