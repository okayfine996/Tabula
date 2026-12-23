use odbc_api::TablesRow;

use super::*;
use crate::i18n::{tf, tr};

fn rule(value: Option<i16>) -> String {
    match value {
        Some(0) => "CASCADE",
        Some(1) => "RESTRICT",
        Some(2) => "SET NULL",
        Some(3) => "NO ACTION",
        Some(4) => "SET DEFAULT",
        _ => "",
    }
    .to_string()
}
impl Session {
    pub(super) fn default_schema(&self, user: &str) -> String {
        let name = self.name.to_ascii_lowercase();
        let query = if name.contains("oracle") {
            Some("SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM DUAL")
        } else if name.contains("sql server") {
            Some("SELECT SCHEMA_NAME()")
        } else if name.contains("snowflake") || name.contains("postgres") {
            Some("SELECT CURRENT_SCHEMA()")
        } else {
            None
        };
        if let Some(sql) = query
            && let Ok(Some(mut cursor)) = self.conn.execute(sql, (), None)
            && let Ok(Some(mut row)) = cursor.next_row()
        {
            let mut value = vec![];
            if row.get_wide_text(1, &mut value).unwrap_or(false)
                && let Ok(text) = String::from_utf16(&value)
                && !text.is_empty()
            {
                return text;
            }
        }
        if let Ok(schemas) = self.schemas() {
            for candidate in [user, "public", "dbo"] {
                if let Some(found) = schemas.iter().find(|n| n.eq_ignore_ascii_case(candidate)) {
                    return found.clone();
                }
            }
            if schemas.len() == 1 {
                return schemas[0].clone();
            }
        }
        String::new()
    }
    fn catalog(&self, schema: &str) -> Result<Vec<TablesRow>> {
        let list = self.conn.tables("", schema, "%", "TABLE,VIEW")?;
        let mut result = vec![];
        for item in list {
            let row = item?;
            if schema.is_empty() || row.schema.as_str()?.unwrap_or_default() == schema {
                ensure!(
                    result.len() < 50_000,
                    tr("数据源包含超过 5 万个对象，请指定模式缩小范围")
                );
                result.push(row);
            }
        }
        Ok(result)
    }
    pub(super) fn schemas(&self) -> Result<Vec<String>> {
        let mut result = BTreeSet::new();
        if let Ok(list) = self.conn.tables("", "%", "", "") {
            for row in list {
                let Ok(row) = row else { break };
                if let Some(name) = row.schema.as_str()?.filter(|v| !v.is_empty()) {
                    result.insert(name.to_owned());
                }
            }
        }
        if result.is_empty() {
            for row in self.catalog("")? {
                if let Some(name) = row.schema.as_str()?.filter(|v| !v.is_empty()) {
                    result.insert(name.to_owned());
                }
            }
        }
        if !self.schema.is_empty() {
            result.insert(self.schema.clone());
        }
        Ok(result.into_iter().collect())
    }
    pub(super) fn objects(&self, views: bool) -> Result<Vec<String>> {
        let mut names = vec![];
        for row in self.catalog(&self.schema)? {
            let ty = row.table_type.as_str()?.unwrap_or("").to_ascii_uppercase();
            if ty.contains("VIEW") != views || ty.contains("SYSTEM") {
                continue;
            }
            if self.schema.is_empty() && row.schema.as_str()?.is_some_and(|v| !v.is_empty()) {
                continue;
            }
            if let Some(name) = row.table.as_str()?.filter(|s| !s.is_empty()) {
                names.push(name.to_owned());
            }
        }
        names.sort();
        names.dedup();
        Ok(names)
    }
    fn keys(&self, name: &str) -> Result<BTreeSet<String>> {
        let schema = (!self.schema.is_empty()).then_some(self.schema.as_str());
        let mut out = BTreeSet::new();
        for row in self.conn.primary_keys(None, schema, name)? {
            let row = row?;
            if row.table.as_str()? == Some(name)
                && let Some(column) = row.column.as_str()?
            {
                out.insert(column.to_owned());
            }
        }
        Ok(out)
    }
    fn foreign_keys(&self, name: &str) -> Result<Vec<ForeignKeySchema>> {
        let mut keys = vec![];
        for row in self.conn.foreign_keys("", "", "", "", &self.schema, name)? {
            let r = row?;
            if r.fk_table.as_str()? != Some(name)
                || r.fk_schema.as_str()?.unwrap_or_default() != self.schema
            {
                continue;
            }
            keys.push(ForeignKeySchema {
                name: r.fk_name.as_str()?.unwrap_or("").into(),
                column: r.fk_column.as_str()?.unwrap_or("").into(),
                referenced_table: r.pk_table.as_str()?.unwrap_or("").into(),
                referenced_schema: r
                    .pk_schema
                    .as_str()?
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                referenced_column: r.pk_column.as_str()?.unwrap_or("").into(),
                on_update: rule(r.update_rule.into_opt()),
                on_delete: rule(r.delete_rule.into_opt()),
            });
        }
        Ok(keys)
    }
    pub(super) fn describe(&self, table: &str) -> Result<TableSchema> {
        // Drivers may implement SQLColumns as a pattern search; always
        // re-check names, including literal underscores and percent signs.
        let keys = self.keys(table).unwrap_or_default();
        let mut columns = vec![];
        for row in self.conn.columns("", &self.schema, table, "%")? {
            let r = row?;
            if r.table.as_str()? != Some(table) || r.schema.as_str()?.unwrap_or("") != self.schema {
                continue;
            }
            let name = r
                .column_name
                .as_str()?
                .context(tr("ODBC 字段名为空"))?
                .to_string();
            let mut data_type = r.type_name.as_str()?.unwrap_or_default().to_string();
            if let Some(size) = r.column_size.into_opt().filter(|&n| n > 0) {
                match data_type.to_ascii_uppercase().as_str() {
                    "VARCHAR" | "CHAR" | "NVARCHAR" | "NCHAR" | "VARBINARY" | "VARCHAR2" => {
                        data_type.push_str(&format!("({size})"))
                    }
                    "NUMERIC" | "DECIMAL" | "NUMBER" => {
                        if let Some(scale) = r.decimal_digits.into_opt().filter(|&n| n >= 0) {
                            data_type.push_str(&format!("({size},{scale})"));
                        }
                    }
                    _ => {}
                }
            }
            columns.push((
                r.ordinal_position,
                TableColumn {
                    primary_key: keys.contains(&name),
                    name,
                    data_type,
                    nullable: r.nullable != 0,
                    default_value: r.column_default.as_str()?.map(str::to_string),
                    extra: String::new(),
                    comment: r
                        .remarks
                        .as_str()?
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                },
            ));
        }
        ensure!(
            !columns.is_empty(),
            tf!(
                "驱动未返回表 {table} 的字段，请检查模式或权限",
                "The driver returned no columns for table {table}. Check the schema or permissions"
            )
        );
        columns.sort_by_key(|(ordinal, _)| *ordinal);
        Ok(TableSchema {
            name: table.to_owned(),
            columns: columns.into_iter().map(|(_, col)| col).collect(),
            indexes: vec![],
            foreign_keys: self.foreign_keys(table).unwrap_or_default(),
            ddl: String::new(),
        })
    }
}
