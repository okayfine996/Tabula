//! Objects of MySQL and MariaDB beside table columns.
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;

use super::dialect::RULES;
use crate::{
    db::{QueryResultSet, sql_splitter::words},
    engine::{BEFORE_AND_AFTER, ObjectRules, Objects, Parts},
    i18n::{tf, tr},
    studio::{
        Source,
        object::{Kind, Object, field, owner_definition, schema_or},
    },
};

/// `kinds` differs: only MariaDB has sequences.
pub(super) struct Catalog {
    pub kinds: &'static [Kind],
}

pub(super) static MYSQL: Catalog = Catalog {
    kinds: &[
        Kind::Table,
        Kind::View,
        Kind::Index,
        Kind::Partition,
        Kind::Trigger,
        Kind::Function,
        Kind::Procedure,
        Kind::Event,
        Kind::Database,
    ],
};
pub(super) static MARIADB: Catalog = Catalog {
    kinds: &[
        Kind::Table,
        Kind::View,
        Kind::Index,
        Kind::Partition,
        Kind::Trigger,
        Kind::Function,
        Kind::Procedure,
        Kind::Sequence,
        Kind::Event,
        Kind::Database,
    ],
};

static OBJECTS: ObjectRules = ObjectRules {
    timings: BEFORE_AND_AFTER,
    toggles: &[Kind::Event],
    refreshes: false,
    starter_columns: "id BIGINT AUTO_INCREMENT PRIMARY KEY,\n    name VARCHAR(255) NOT NULL",
    starter_suffix: "",
};

#[async_trait]
impl Objects for Catalog {
    fn kinds(&self) -> &'static [Kind] {
        self.kinds
    }

    fn rules(&self) -> &'static ObjectRules {
        &OBJECTS
    }

    fn list(&self, db: &Source, kind: Kind) -> Option<String> {
        let schema = schema_or(db, "database()");
        Some(match kind {
            Kind::Partition => format!(
                "SELECT DISTINCT partition_name, table_name, table_schema, '', concat_ws(' ', \
                 partition_method, partition_expression, partition_description), '', \
                 partition_ordinal_position FROM information_schema.partitions WHERE \
                 table_schema={schema} AND partition_name IS NOT NULL ORDER BY 2,7"
            ),
            Kind::Function | Kind::Procedure => format!(
                "SELECT routine_name,'',routine_schema,'',COALESCE(dtd_identifier,\
                 sql_data_access),''
            FROM information_schema.routines WHERE routine_schema={schema} AND routine_type='{}' \
                 ORDER BY 1",
                kind.keyword()
            ),
            Kind::Event => format!(
                "SELECT event_name,'',event_schema,'',CASE status WHEN 'ENABLED' THEN '{}' WHEN \
                 'DISABLED' THEN '{}' ELSE status END,'' FROM information_schema.events WHERE \
                 event_schema={schema} ORDER BY 1",
                tr("已启用"),
                tr("已停用"),
            ),
            Kind::Trigger => format!(
                "SELECT trigger_name,event_object_table,trigger_schema,'',concat(action_timing,' \
                 ',event_manipulation),''
            FROM information_schema.triggers WHERE trigger_schema={schema} ORDER BY 2,1"
            ),
            Kind::Index => format!(
                "SELECT index_name,table_name,table_schema,'',group_concat(column_name ORDER BY \
                 seq_in_index SEPARATOR ', '),''
            FROM information_schema.statistics WHERE table_schema={schema} GROUP BY \
                 table_schema,table_name,index_name ORDER BY 2,1"
            ),
            Kind::Sequence => format!(
                "SELECT table_name,'',table_schema,'','SEQUENCE','' FROM \
                 information_schema.tables WHERE table_schema={schema} AND table_type='SEQUENCE' \
                 ORDER BY 1"
            ),
            _ => return None,
        })
    }

    fn drop(&self, db: &Source, object: &Object) -> String {
        let keyword = object.kind.keyword();
        let (name, table) = (RULES.quote(&object.name), object.table(db));
        match object.kind {
            Kind::Index if object.name == "PRIMARY" => {
                format!("ALTER TABLE {table} DROP PRIMARY KEY;")
            }
            Kind::Index => format!("DROP INDEX {name} ON {table};"),
            Kind::Partition => format!("ALTER TABLE {table} DROP PARTITION {name};"),
            _ => format!("DROP {keyword} {};", object.target(db)),
        }
    }

    fn renames(&self, object: &Object) -> bool {
        matches!(object.kind, Kind::Table | Kind::View)
            || object.kind == Kind::Index && object.name != "PRIMARY"
    }

    fn rename(&self, db: &Source, object: &Object, new: &str) -> String {
        if object.kind == Kind::Index {
            return format!(
                "ALTER TABLE {} RENAME INDEX {} TO {};",
                object.table(db),
                RULES.quote(&object.name),
                RULES.quote(new)
            );
        }
        let new = db.object(new);
        format!("RENAME TABLE {} TO {new};", object.target(db))
    }

    fn toggle(&self, db: &Source, object: &Object, state: &str) -> Option<String> {
        Some(format!("ALTER EVENT {} {state};", object.target(db)))
    }

    fn sequence(&self, name: &str, start: i64, increment: i64, cycle: bool) -> String {
        let cycle = if cycle { "CYCLE" } else { "NOCYCLE" };
        format!("CREATE SEQUENCE {name}\n    START WITH {start} INCREMENT BY {increment} {cycle};")
    }

    fn call(&self, db: &Source, object: &Object, args: &str) -> Option<String> {
        let target = object.path(db);
        match object.kind {
            Kind::Function => Some(format!("SELECT {target}({args});")),
            Kind::Procedure => Some(format!("CALL {target}({args});")),
            _ => None,
        }
    }

    /// A `PARTITION BY` clause partitions the whole table.
    fn partition(&self, parts: &Parts<'_>) -> Result<String> {
        let (table, body) = (&parts.table.name, parts.body);
        if words(body).starts_with(&["PARTITION".into(), "BY".into()]) {
            return Ok(format!("ALTER TABLE {table}\n{body};"));
        }
        Ok(format!(
            "ALTER TABLE {table}\n    ADD PARTITION (PARTITION {} {body});",
            parts.short
        ))
    }

    fn trigger(&self, parts: &Parts<'_>) -> Result<String> {
        let Parts {
            name, table, body, ..
        } = parts;
        let (timing, event, table) = (parts.timing.sql(), parts.event.sql(), &table.name);
        Ok(format!(
            "DELIMITER //\nCREATE TRIGGER {name}\n{timing} {event} ON {table}\nFOR EACH \
             ROW\nBEGIN\n    {body};\nEND//\nDELIMITER ;"
        ))
    }

    fn function(&self, parts: &Parts<'_>) -> Result<String> {
        let (name, expression) = (parts.name, parts.body_or("x * 2"));
        Ok(format!(
            "CREATE FUNCTION {name}(x INT) RETURNS INT\nNO SQL\nRETURN {expression};"
        ))
    }

    fn procedure(&self, parts: &Parts<'_>) -> Result<String> {
        let (name, body) = (parts.name, parts.body_or("SELECT 1"));
        Ok(format!(
            "DELIMITER //\nCREATE PROCEDURE {name}()\nBEGIN\n    {body};\nEND//\nDELIMITER ;"
        ))
    }

    async fn definition(&self, db: &Source, object: &Object) -> Result<Option<String>> {
        match object.kind {
            Kind::Index => owner_definition(db, &object.parent).await.map(Some),
            Kind::Partition => {
                let definition = db.schema(&object.parent).await?.ddl;
                ensure!(!definition.is_empty(), tr("请在表结构中查看分区"));
                Ok(Some(tf!(
                    "-- 分区所属表的定义\n{definition}",
                    "-- Definition of the table that owns the partition\n{definition}"
                )))
            }
            kind => {
                let sql = format!("SHOW CREATE {} {}", kind.keyword(), object.target(db));
                show_create(&db.rows(&sql).await?).map(Some)
            }
        }
    }
}

fn show_create(set: &QueryResultSet) -> Result<String> {
    let row = set.rows.first().context(tr("未找到对象"))?;
    let n = set
        .columns
        .iter()
        .position(|c| {
            c.name.to_ascii_lowercase().starts_with("create ")
                || c.name.eq_ignore_ascii_case("SQL Original Statement")
        })
        .context(tr("服务器没有返回对象定义"))?;
    let value = field(row, n);
    ensure!(
        !value.is_empty(),
        tr("服务器没有返回对象定义，请检查账户权限")
    );
    Ok(value)
}
