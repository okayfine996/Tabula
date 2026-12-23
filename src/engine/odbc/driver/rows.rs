use super::*;
use crate::i18n::{tf, tr};

// Interactive ODBC reads must fit into the same in-memory import pipeline
// as files. Exceeding a bound fails the whole read, never a partial import.
const MAX_CELLS: usize = 8_000_000;
const MAX_BYTES: usize = 256 * 1024 * 1024;
const MAX_ROWS: usize = 250_000;

fn convert(ty: &DataType, text: String) -> DbValue {
    match ty {
        DataType::TinyInt | DataType::SmallInt | DataType::Integer | DataType::BigInt => text
            .parse::<i64>()
            .map(DbValue::Int)
            .unwrap_or(DbValue::Text(text)),
        DataType::Float { .. } | DataType::Real | DataType::Double => text
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map(DbValue::Float)
            .unwrap_or(DbValue::Text(text)),
        DataType::Bit => match text.as_str() {
            "0" | "false" => DbValue::Bool(false),
            "1" | "true" => DbValue::Bool(true),
            _ => DbValue::Text(text),
        },
        DataType::Date | DataType::Time { .. } | DataType::Timestamp { .. } => {
            DbValue::DateTime(text)
        }
        // DECIMAL and NUMERIC must not be rounded to floating point.
        _ => DbValue::Text(text),
    }
}

impl Session {
    pub(super) fn filter(&self, clause: Option<&str>) -> Result<String> {
        if let Some(filter) = clause.map(str::trim).filter(|s| !s.is_empty()) {
            sql_splitter::validate_where_fragment(filter, &self.parser())?;
            Ok(format!(" WHERE {filter}"))
        } else {
            Ok(String::new())
        }
    }

    pub(super) fn page(&self, r: &PageQueryRequest) -> Result<(String, u64)> {
        let mut sql = format!(
            "SELECT * FROM {}{}",
            self.qualified(&r.table)?,
            self.filter(r.where_clause.as_deref())?
        );
        if !r.order_by.is_empty() {
            let order = r
                .order_by
                .iter()
                .map(|(name, desc)| {
                    Ok(format!(
                        "{} {}",
                        self.quote(name)?,
                        if *desc { "DESC" } else { "ASC" }
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            sql.push_str(" ORDER BY ");
            sql.push_str(&order.join(", "));
        }
        let name = self.name.to_ascii_lowercase();
        let skip = if matches!(
            self.parser(),
            DatabaseKind::Postgres
                | DatabaseKind::Mysql
                | DatabaseKind::MariaDb
                | DatabaseKind::Sqlite
        ) || name.contains("snowflake")
        {
            sql.push_str(&format!(" LIMIT {} OFFSET {}", r.limit, r.offset));
            0
        } else if name.contains("oracle") || name.contains("sql server") {
            if name.contains("sql server") && r.order_by.is_empty() {
                sql.push_str(" ORDER BY (SELECT NULL)");
            }
            sql.push_str(&format!(
                " OFFSET {} ROWS FETCH NEXT {} ROWS ONLY",
                r.offset, r.limit
            ));
            0
        } else {
            r.offset
        };
        Ok((sql, skip))
    }

    pub(super) fn read(
        &self,
        sql: &str,
        guard: &Guard,
        cancel: Option<&tokio_util::sync::CancellationToken>,
        skip: u64,
        limit: Option<usize>,
    ) -> Result<QueryResultSet> {
        let check = || {
            guard.check()?;
            ensure!(
                !cancel.is_some_and(|t| t.is_cancelled()),
                tr("已停止读取数据源")
            );
            Ok(())
        };
        check()?;
        ensure!(!sql.contains('\0'), tr("SQL 不能包含空字符"));
        let mut stmt = self.conn.preallocate()?;
        // SQL_ATTR_QUERY_TIMEOUT is optional for drivers. Apply where supported.
        let _ = stmt.set_query_timeout_sec(60);
        let Some(mut cursor) = stmt.execute(sql, ())? else {
            return Ok(QueryResultSet {
                rows: Arc::default(),
                columns: Vec::new(),
                affected_rows: stmt.row_count()?.unwrap_or_default() as u64,
            });
        };
        let columns = cursor
            .column_names()?
            .map(|label| label.map(|name| Column { name }))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        ensure!(
            (1..=4096).contains(&columns.len()),
            tr("ODBC 结果的列数超出范围")
        );
        let types = (1..=columns.len())
            .map(|i| cursor.col_data_type(i as u16))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut rows = Vec::new();
        let mut bytes = 0usize;
        for _ in 0..skip {
            check()?;
            if cursor.next_row()?.is_none() {
                return Ok(QueryResultSet {
                    columns,
                    rows: Arc::new(rows),
                    affected_rows: 0,
                });
            }
        }
        while limit.is_none_or(|n| rows.len() < n) {
            check()?;
            let Some(mut row) = cursor.next_row()? else {
                break;
            };
            ensure!(
                rows.len() < MAX_ROWS && (rows.len() + 1) * columns.len() <= MAX_CELLS,
                tr("结果超过 25 万行或 800 万单元格，请分批查询")
            );
            let mut out = Vec::with_capacity(columns.len());
            for (index, ty) in types.iter().enumerate() {
                let i = index as u16 + 1;
                let val = if matches!(
                    ty,
                    DataType::Binary { .. }
                        | DataType::Varbinary { .. }
                        | DataType::LongVarbinary { .. }
                ) {
                    let mut buf = vec![];
                    if row.get_binary(i, &mut buf)? {
                        bytes = bytes.saturating_add(buf.len());
                        DbValue::Bytes(buf)
                    } else {
                        DbValue::Null
                    }
                } else {
                    let mut buf = vec![];
                    if row.get_wide_text(i, &mut buf)? {
                        let text = String::from_utf16(&buf).with_context(|| {
                            tf!(
                                "第 {} 行第 {i} 列的字符编码无效",
                                "Row {}, column {i} has an invalid character encoding",
                                rows.len() + 1
                            )
                        })?;
                        bytes = bytes.saturating_add(text.len());
                        convert(ty, text)
                    } else {
                        DbValue::Null
                    }
                };
                ensure!(bytes <= MAX_BYTES, tr("ODBC 结果超过 256 MiB，请分批查询"));
                out.push(val);
            }
            rows.push(out);
        }
        check()?;
        Ok(QueryResultSet {
            columns,
            affected_rows: 0,
            rows: Arc::new(rows),
        })
    }
}
