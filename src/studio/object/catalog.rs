use super::*;

fn query(db: &Source, kind: Kind) -> Result<String> {
    // name, parent table, namespace, routine identity args, summary, optional definition
    let ns = text_literal(&db.kind, &db.namespace);
    let pg_schema = if db.namespace.is_empty() {
        "current_schema()".into()
    } else {
        ns.clone()
    };
    let mysql_schema = if db.namespace.is_empty() {
        "database()".into()
    } else {
        ns.clone()
    };
    let sql = match (&db.kind, kind) {
        (Db::Sqlite, Kind::Trigger | Kind::Index) => {
            let ty = kind.keyword().to_ascii_lowercase();
            format!(
                "SELECT name, tbl_name, '', '', '', sql FROM main.sqlite_master WHERE type='{ty}' \
                 AND sql IS NOT NULL ORDER BY tbl_name,name"
            )
        }
        (Db::Postgres, Kind::Trigger) => format!(
            "SELECT t.tgname::text, c.relname::text, n.nspname::text, '', t.tgenabled::text, \
             pg_catalog.pg_get_triggerdef(t.oid,true)
            FROM pg_catalog.pg_trigger t JOIN pg_catalog.pg_class c ON c.oid=t.tgrelid
            JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
            WHERE NOT t.tgisinternal AND n.nspname={pg_schema} ORDER BY 2,1"
        ),
        (Db::Postgres, Kind::Index) => format!(
            "SELECT indexname::text,tablename::text,schemaname::text,'','',indexdef FROM \
             pg_catalog.pg_indexes WHERE schemaname={pg_schema} ORDER BY 2,1"
        ),
        (Db::Postgres, Kind::Materialized) => format!(
            "SELECT matviewname::text,'',schemaname::text,'',matviewowner::text,definition FROM \
             pg_catalog.pg_matviews WHERE schemaname={pg_schema} ORDER BY 1"
        ),
        (Db::Postgres, Kind::Sequence) => format!(
            "SELECT sequencename::text,'',schemaname::text,'',concat('步长 ', increment_by, ' · \
             起点 ', start_value),
            format('CREATE SEQUENCE %I.%I AS %s START WITH %s INCREMENT BY %s MINVALUE %s MAXVALUE \
             %s CACHE %s \
             %s',schemaname,sequencename,data_type,start_value,increment_by,min_value,max_value,\
             cache_size,CASE WHEN cycle THEN 'CYCLE' ELSE 'NO CYCLE' END)
            FROM pg_catalog.pg_sequences WHERE schemaname={pg_schema} ORDER BY 1"
        ),
        (Db::Postgres, Kind::Function | Kind::Procedure) => {
            let types = if kind == Kind::Function {
                "'f','w'"
            } else {
                "'p'"
            };
            format!(
                "SELECT p.proname::text,'',n.nspname::text,pg_catalog.\
                 pg_get_function_identity_arguments(p.oid),l.lanname::text,p.oid::text
                FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid=p.pronamespace \
                 JOIN pg_catalog.pg_language l ON p.prolang=l.oid
                WHERE p.prokind IN ({types}) AND n.nspname={pg_schema} ORDER BY 1,4"
            )
        }
        (Db::Mysql, Kind::Function | Kind::Procedure) => format!(
            "SELECT routine_name,'',routine_schema,'',COALESCE(dtd_identifier,sql_data_access),''
            FROM information_schema.routines WHERE routine_schema={mysql_schema} AND \
             routine_type='{}' ORDER BY 1",
            kind.keyword()
        ),
        (Db::Mysql, Kind::Event) => format!(
            "SELECT event_name,'',event_schema,'',status,'' FROM information_schema.events WHERE \
             event_schema={mysql_schema} ORDER BY 1"
        ),
        (Db::Mysql, Kind::Trigger) => format!(
            "SELECT trigger_name,event_object_table,trigger_schema,'',concat(action_timing,' \
             ',event_manipulation),''
            FROM information_schema.triggers WHERE trigger_schema={mysql_schema} ORDER BY 2,1"
        ),
        (Db::Mysql, Kind::Index) => format!(
            "SELECT index_name,table_name,table_schema,'',group_concat(column_name ORDER BY \
             seq_in_index SEPARATOR ', '),''
            FROM information_schema.statistics WHERE table_schema={mysql_schema} GROUP BY \
             table_schema,table_name,index_name ORDER BY 2,1"
        ),
        (Db::SqlServer, Kind::Index) => {
            "SELECT i.name,o.name,s.name,'',i.type_desc,'' FROM sys.indexes i JOIN sys.objects o \
             ON i.object_id=o.object_id JOIN sys.schemas s ON o.schema_id=s.schema_id WHERE i.name \
             IS NOT NULL AND o.is_ms_shipped=0 ORDER BY 3,2,1"
                .into()
        }
        (Db::SqlServer, Kind::Schema) => "SELECT name, '', '', '', USER_NAME(principal_id), '' \
                                          FROM sys.schemas ORDER BY name"
            .into(),
        (Db::SqlServer, Kind::Sequence) => {
            "SELECT q.name,'',s.name,'',TYPE_NAME(q.user_type_id), CONCAT('CREATE SEQUENCE \
             ',QUOTENAME(s.name),'.',QUOTENAME(q.name),' AS ',TYPE_NAME(q.user_type_id),' START \
             WITH ',CAST(q.start_value AS nvarchar(100)), ' INCREMENT BY ',CAST(q.increment AS \
             nvarchar(100)), ' MINVALUE ',CAST(q.minimum_value AS nvarchar(100)), ' MAXVALUE \
             ',CAST(q.maximum_value AS nvarchar(100)), CASE q.is_cycling WHEN 1 THEN ' CYCLE' ELSE \
             ' NO CYCLE' END) FROM sys.sequences q JOIN sys.schemas s ON q.schema_id=s.schema_id \
             ORDER BY 3,1"
                .into()
        }
        (Db::SqlServer, Kind::Function | Kind::Procedure | Kind::Trigger) => {
            let codes = match kind {
                Kind::Function => "'FN','IF','TF','FS','FT'",
                Kind::Trigger => "'TR','TA'",
                _ => "'P','PC'",
            };
            format!(
                "SELECT o.name,OBJECT_NAME(o.parent_object_id),s.name,'',o.type_desc,\
                 OBJECT_DEFINITION(o.object_id) FROM sys.objects o JOIN sys.schemas s ON \
                 o.schema_id=s.schema_id WHERE o.type IN ({codes}) AND o.is_ms_shipped=0 ORDER BY \
                 3,1"
            )
        }
        _ => bail!("当前数据库不支持浏览这类对象"),
    };
    Ok(sql)
}

pub async fn list(db: &Source, kind: Kind) -> Result<Vec<Object>> {
    ensure!(
        Kind::available(&db.kind).contains(&kind),
        "不支持的对象类型"
    );
    let names = match kind {
        Kind::Table => Some(db.driver.list_tables(&db.namespace).await?),
        Kind::View => Some(db.driver.list_views(&db.namespace).await?),
        Kind::Database => Some(db.driver.list_databases().await?),
        Kind::Schema if db.kind == Db::Postgres => Some(db.driver.list_schemas().await?),
        _ => None,
    };
    if let Some(names) = names {
        return Ok(names
            .into_iter()
            .map(|name| Object {
                kind,
                name,
                parent: String::new(),
                schema: String::new(),
                arguments: String::new(),
                description: String::new(),
                definition: String::new(),
            })
            .collect());
    }
    let rows = db.rows(&query(db, kind)?).await?;
    Ok(rows
        .rows
        .iter()
        .map(|row| Object {
            kind,
            name: field(row, 0),
            parent: field(row, 1),
            schema: field(row, 2),
            arguments: field(row, 3),
            description: field(row, 4),
            definition: field(row, 5),
        })
        .collect())
}

fn show_create(set: &QueryResultSet) -> Result<String> {
    let row = set.rows.first().context("未找到对象")?;
    let n = set
        .columns
        .iter()
        .position(|c| {
            c.name.to_ascii_lowercase().starts_with("create ")
                || c.name.eq_ignore_ascii_case("SQL Original Statement")
        })
        .context("服务器没有返回对象定义")?;
    let value = field(row, n);
    ensure!(!value.is_empty(), "服务器没有返回对象定义，请检查账户权限");
    Ok(value)
}
impl Object {
    pub async fn definition(&self, db: &Source) -> Result<String> {
        let name = self.qualified(db);
        let code = match (&db.kind, self.kind) {
            (_, Kind::Table) => db.schema(&self.name).await?.ddl,
            (_, Kind::View) => db.driver.describe_view(&db.namespace, &self.name).await?,
            (Db::Postgres, Kind::Materialized) => {
                format!("CREATE MATERIALIZED VIEW {name} AS\n{}", self.definition)
            }
            (Db::Postgres, Kind::Function | Kind::Procedure) => {
                let oid = self.definition.parse::<u32>()?;
                let set = db
                    .rows(&format!("SELECT pg_catalog.pg_get_functiondef({oid}::oid)"))
                    .await?;
                set.rows
                    .first()
                    .map(|r| field(r, 0))
                    .context("未找到例程")?
            }
            (Db::Mysql | Db::SqlServer, Kind::Index) => {
                let table = if self.schema.is_empty() || db.kind != Db::SqlServer {
                    self.parent.clone()
                } else {
                    format!("{}.{}", self.schema, self.parent)
                };
                let definition = db.schema(&table).await?.ddl;
                ensure!(!definition.is_empty(), "请在表结构中查看索引");
                format!("-- 索引所属表的定义\n{definition}")
            }
            (Db::Mysql, _) => {
                let result = db
                    .rows(&format!("SHOW CREATE {} {name}", self.kind.keyword()))
                    .await?;
                show_create(&result)?
            }
            (Db::Clickhouse, Kind::Database) => {
                let result = db.rows(&format!("SHOW CREATE DATABASE {name}")).await?;
                result
                    .rows
                    .first()
                    .map(|r| field(r, 0))
                    .context("未找到数据库")?
            }
            (_, Kind::Schema | Kind::Database) => format!(
                "-- 基础创建语句，不包含权限及自定义选项\nCREATE {} {name}",
                self.kind.keyword()
            ),
            _ => self.definition.clone(),
        };
        ensure!(
            !code.trim().is_empty(),
            "服务器没有返回定义，可能需要查看定义的权限"
        );
        Ok(format!("{};", code.trim_end().trim_end_matches(';')))
    }
}
