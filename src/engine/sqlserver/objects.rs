//! Objects of SQL Server beside table columns.
use anyhow::{Result, ensure};
use async_trait::async_trait;

use super::dialect::RULES;
use crate::{
    db::{listed_name, sql_splitter::words},
    engine::{ObjectRules, Objects, Parts, sqlserver::driver::TYPE_SQL},
    i18n::tr,
    studio::{
        Source,
        object::{Kind, Object, Timing, owner_definition},
    },
};

pub(super) struct Catalog;

static OBJECTS: ObjectRules = ObjectRules {
    timings: &[Timing::After, Timing::Instead],
    toggles: &[Kind::Trigger],
    refreshes: false,
    starter_columns: "id BIGINT IDENTITY(1,1) PRIMARY KEY,\n    name NVARCHAR(255) NOT NULL",
    starter_suffix: "",
};

#[async_trait]
impl Objects for Catalog {
    fn kinds(&self) -> &'static [Kind] {
        &[
            Kind::Table,
            Kind::View,
            Kind::Index,
            Kind::Trigger,
            Kind::Function,
            Kind::Procedure,
            Kind::Sequence,
            Kind::ObjectType,
            Kind::Synonym,
            Kind::Schema,
            Kind::Database,
        ]
    }

    fn rules(&self) -> &'static ObjectRules {
        &OBJECTS
    }

    fn list(&self, _db: &Source, kind: Kind) -> Option<String> {
        Some(match kind {
            Kind::Index => "SELECT i.name,o.name,s.name,'',i.type_desc,'' FROM sys.indexes i JOIN \
                            sys.objects o ON i.object_id=o.object_id JOIN sys.schemas s ON \
                            o.schema_id=s.schema_id WHERE i.name IS NOT NULL AND \
                            o.is_ms_shipped=0 ORDER BY 3,2,1"
                .into(),
            Kind::Schema => "SELECT name, '', '', '', USER_NAME(principal_id), '' FROM \
                             sys.schemas ORDER BY name"
                .into(),
            Kind::Synonym => "SELECT y.name, '', s.name, '', y.base_object_name, CONCAT('CREATE \
                              SYNONYM ', QUOTENAME(s.name), '.', QUOTENAME(y.name), ' FOR ', \
                              y.base_object_name) FROM sys.synonyms y JOIN sys.schemas s ON \
                              s.schema_id = y.schema_id ORDER BY 3, 1"
                .into(),
            Kind::ObjectType => types(),
            Kind::Sequence => {
                "SELECT q.name,'',s.name,'',TYPE_NAME(q.user_type_id), CONCAT('CREATE SEQUENCE \
                 ',QUOTENAME(s.name),'.',QUOTENAME(q.name),' AS ',TYPE_NAME(q.user_type_id),' \
                 START WITH ',CAST(q.start_value AS nvarchar(100)), ' INCREMENT BY \
                 ',CAST(q.increment AS nvarchar(100)), ' MINVALUE ',CAST(q.minimum_value AS \
                 nvarchar(100)), ' MAXVALUE ',CAST(q.maximum_value AS nvarchar(100)), CASE \
                 q.is_cycling WHEN 1 THEN ' CYCLE' ELSE ' NO CYCLE' END) FROM sys.sequences q JOIN \
                 sys.schemas s ON q.schema_id=s.schema_id ORDER BY 3,1"
                    .into()
            }
            Kind::Function | Kind::Procedure | Kind::Trigger => {
                let codes = match kind {
                    Kind::Function => "'FN','IF','TF','FS','FT'",
                    Kind::Trigger => "'TR','TA'",
                    _ => "'P','PC'",
                };
                format!(
                    "SELECT o.name,OBJECT_NAME(o.parent_object_id),s.name,'',o.type_desc,\
                     OBJECT_DEFINITION(o.object_id) FROM sys.objects o JOIN sys.schemas s ON \
                     o.schema_id=s.schema_id WHERE o.type IN ({codes}) AND o.is_ms_shipped=0 \
                     ORDER BY 3,1"
                )
            }
            _ => return None,
        })
    }

    fn target(&self, db: &Source, object: &Object) -> String {
        if object.kind == Kind::Index {
            RULES.quote(&object.name)
        } else {
            object.path(db)
        }
    }

    fn drop(&self, db: &Source, object: &Object) -> String {
        let (keyword, name) = (object.kind.keyword(), object.target(db));
        if object.kind == Kind::Index {
            format!("DROP INDEX {name} ON {};", object.table(db))
        } else {
            format!("DROP {keyword} {name};")
        }
    }

    /// `sp_rename` leaves the old name in the stored text of views, triggers and routines.
    fn renames(&self, object: &Object) -> bool {
        matches!(object.kind, Kind::Table | Kind::Index | Kind::Sequence)
    }

    /// The old name is a path that needs quotes. The new one is taken as it is.
    fn rename(&self, db: &Source, object: &Object, new: &str) -> String {
        let old = object.target(db);
        let new = text(new);
        if object.kind == Kind::Index {
            let path = text(&format!("{}.{old}", object.table(db)));
            format!("EXEC sp_rename {path}, {new}, N'INDEX';")
        } else {
            format!("EXEC sp_rename {}, {new};", text(&old))
        }
    }

    fn toggle(&self, db: &Source, object: &Object, state: &str) -> Option<String> {
        Some(format!(
            "{state} TRIGGER {} ON {};",
            RULES.quote(&object.name),
            object.table(db)
        ))
    }

    fn call(&self, db: &Source, object: &Object, args: &str) -> Option<String> {
        let target = object.path(db);
        match object.kind {
            Kind::Function if object.description.contains("TABLE_VALUED") => {
                Some(format!("SELECT * FROM {target}({args});"))
            }
            Kind::Function => Some(format!("SELECT {target}({args});")),
            Kind::Procedure if args.is_empty() => Some(format!("EXEC {target};")),
            Kind::Procedure => Some(format!("EXEC {target} {args};")),
            _ => None,
        }
    }

    fn object_type(&self, parts: &Parts<'_>) -> Result<String> {
        let Parts { name, body, .. } = parts;
        ensure!(
            matches!(words(body).first().map(String::as_str), Some("FROM" | "AS")),
            tr("类型定义应以 FROM 或 AS TABLE 开头")
        );
        Ok(format!("CREATE TYPE {name} {body};"))
    }

    fn trigger(&self, parts: &Parts<'_>) -> Result<String> {
        // A trigger has to be in the schema of its table.
        let table = listed_name(&parts.db.kind, parts.table.listed);
        let (schema, _) = table.split_once('.').unwrap_or(("dbo", ""));
        let schema = RULES.quote(schema);
        Ok(format!(
            "CREATE TRIGGER {schema}.{} ON {}\n{} {}\nAS\nBEGIN\n    SET NOCOUNT ON;\n    \
             {};\nEND;",
            parts.short,
            parts.table.name,
            parts.timing.sql(),
            parts.event.sql(),
            parts.body
        ))
    }

    fn function(&self, parts: &Parts<'_>) -> Result<String> {
        let (name, expression) = (parts.name, parts.body_or("@x * 2"));
        Ok(format!(
            "CREATE FUNCTION {name}(@x INT)\nRETURNS INT AS BEGIN\n    RETURN {expression};\nEND;"
        ))
    }

    fn procedure(&self, parts: &Parts<'_>) -> Result<String> {
        let (name, body) = (parts.name, parts.body_or("SELECT 1"));
        Ok(format!(
            "CREATE PROCEDURE {name}\nAS BEGIN\n    SET NOCOUNT ON;\n    {body};\nEND;"
        ))
    }

    fn hint(&self, kind: Kind) -> Option<&'static str> {
        (kind == Kind::ObjectType).then(|| {
            tr("别名类型填写 FROM nvarchar(8) NOT NULL，表类型填写 AS TABLE (id int NOT NULL)")
        })
    }

    async fn definition(&self, db: &Source, object: &Object) -> Result<Option<String>> {
        if object.kind != Kind::Index {
            return Ok(None);
        }
        let table = if object.schema.is_empty() {
            object.parent.clone()
        } else {
            format!("{}.{}", object.schema, object.parent)
        };
        owner_definition(db, &table).await.map(Some)
    }
}

/// Alias types and table types. A table type is described by its columns only, so one with more
/// than that gets a note.
fn types() -> String {
    let base = TYPE_SQL.replace("ty.", "b.").replace("c.", "t.");
    format!(
        "SELECT t.name, '', s.name, '', CASE WHEN t.is_table_type = 1 THEN 'TABLE' ELSE {base} \
         END, CASE WHEN t.is_table_type = 1 THEN CONCAT(CASE WHEN EXISTS (SELECT 1 FROM \
         sys.indexes i WHERE i.object_id = tt.type_table_object_id AND i.index_id > 0) OR EXISTS \
         (SELECT 1 FROM sys.objects o WHERE o.parent_object_id = tt.type_table_object_id) OR \
         EXISTS (SELECT 1 FROM sys.columns c WHERE c.object_id = tt.type_table_object_id AND \
         (c.is_computed = 1 OR c.is_identity = 1)) THEN {} ELSE N'' END, N'CREATE TYPE ', \
         QUOTENAME(s.name), N'.', QUOTENAME(t.name), N' AS TABLE (', STUFF((SELECT CONCAT(N', ', \
         QUOTENAME(c.name), N' ', {TYPE_SQL}, CASE WHEN c.is_nullable = 1 THEN N' NULL' ELSE N' \
         NOT NULL' END) FROM sys.columns c JOIN sys.types ty ON ty.user_type_id = c.user_type_id \
         WHERE c.object_id = tt.type_table_object_id ORDER BY c.column_id FOR XML PATH(''), \
         TYPE).value('.', 'nvarchar(max)'), 1, 2, N''), N')') ELSE CONCAT(N'CREATE TYPE ', \
         QUOTENAME(s.name), N'.', QUOTENAME(t.name), N' FROM ', {base}, CASE WHEN t.is_nullable = \
         1 THEN N' NULL' ELSE N' NOT NULL' END) END FROM sys.types t JOIN sys.schemas s ON \
         s.schema_id = t.schema_id LEFT JOIN sys.table_types tt ON tt.user_type_id = \
         t.user_type_id LEFT JOIN sys.types b ON b.user_type_id = t.system_type_id WHERE \
         t.is_user_defined = 1 AND t.is_assembly_type = 0 ORDER BY 3, 1",
        text(tr("-- 未包含键、索引、约束、自增和计算列\n"))
    )
}

fn text(value: &str) -> String {
    RULES.string(value)
}
