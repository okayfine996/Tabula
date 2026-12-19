//! Read-only server observations. Stopping a query produces a separate
//! focused SQL draft and never runs as part of a refresh.
use std::time::Instant;

use anyhow::{Context, Result, ensure};

use super::Source;
use crate::{
    config::connection::DatabaseKind as Db,
    db::{QueryResultSet, value::DbValue},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Topic {
    Summary,
    Sessions,
    Locks,
    Storage,
    Settings,
    Status,
    Indexes,
    Activity,
    Replication,
    Commands,
    Tables,
}

impl Topic {
    pub fn available(db: &Db) -> &'static [Self] {
        use Topic::*;
        match db {
            Db::Odbc => &[Commands],
            Db::Sqlite => &[Summary, Tables, Indexes, Settings, Commands],
            Db::Postgres => &[
                Summary,
                Sessions,
                Locks,
                Storage,
                Settings,
                Status,
                Indexes,
                Activity,
                Replication,
                Commands,
            ],
            Db::Mysql => &[
                Summary, Sessions, Locks, Storage, Settings, Status, Indexes, Activity, Commands,
            ],
            Db::SqlServer => &[
                Summary, Sessions, Locks, Storage, Settings, Status, Activity, Commands,
            ],
            Db::Clickhouse => &[
                Summary, Sessions, Storage, Settings, Status, Activity, Commands,
            ],
            Db::Redis => &[
                Summary,
                Sessions,
                Storage,
                Status,
                Activity,
                Replication,
                Commands,
            ],
            Db::MongoDb => &[Summary, Storage, Status, Commands],
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            Self::Summary => "概览",
            Self::Sessions => "活动会话",
            Self::Locks => "锁与事务",
            Self::Storage => "存储空间",
            Self::Settings => "配置参数",
            Self::Status => "运行指标",
            Self::Indexes => "索引",
            Self::Activity => "活动统计",
            Self::Replication => "复制状态",
            Self::Commands => "本地命令",
            Self::Tables => "数据对象",
        }
    }
    pub fn query(self, db: &Db) -> Option<&'static str> {
        use Topic::*;
        Some(match (db, self) {
            (_, Commands) => return None,
            (Db::Sqlite, Summary) => {
                "SELECT 'SQLite' AS metric, sqlite_version() AS value
UNION ALL SELECT '数据库大小 / B', CAST(page_count*page_size AS TEXT) FROM pragma_page_count, \
                 pragma_page_size
UNION ALL SELECT '空闲页 / B', CAST(freelist_count*page_size AS TEXT) FROM pragma_freelist_count, \
                 pragma_page_size
UNION ALL SELECT '日志模式', journal_mode FROM pragma_journal_mode
UNION ALL SELECT '外键约束', CAST(foreign_keys AS TEXT) FROM pragma_foreign_keys
UNION ALL SELECT '表', CAST(count(*) AS TEXT) FROM main.sqlite_master WHERE type='table' AND name \
                 NOT LIKE 'sqlite_%'
UNION ALL SELECT '视图', CAST(count(*) AS TEXT) FROM main.sqlite_master WHERE type='view'
UNION ALL SELECT '索引', CAST(count(*) AS TEXT) FROM main.sqlite_master WHERE type='index'
UNION ALL SELECT '触发器', CAST(count(*) AS TEXT) FROM main.sqlite_master WHERE type='trigger'"
            }
            (Db::Sqlite, Tables) => {
                "SELECT name, type, tbl_name, rootpage, sql FROM main.sqlite_master WHERE name NOT \
                 LIKE 'sqlite_%' ORDER BY type,name LIMIT 2000"
            }
            (Db::Sqlite, Indexes) => {
                "SELECT m.name AS table_name,i.name AS index_name,i.[unique] AS \
                 unique_index,i.origin,i.partial FROM main.sqlite_master m JOIN \
                 pragma_index_list(m.name,'main') i WHERE m.type='table' ORDER BY 1,2 LIMIT 2000"
            }
            (Db::Sqlite, Settings) => {
                "SELECT 'journal_mode' AS option, journal_mode AS value FROM pragma_journal_mode
UNION ALL SELECT 'user_version',user_version FROM pragma_user_version
UNION ALL SELECT 'page_size',page_size FROM pragma_page_size
UNION ALL SELECT 'cache_size',cache_size FROM pragma_cache_size
UNION ALL SELECT 'synchronous',synchronous FROM pragma_synchronous
UNION ALL SELECT 'auto_vacuum',auto_vacuum FROM pragma_auto_vacuum
UNION ALL SELECT 'compile',compile_options FROM pragma_compile_options"
            }
            (Db::Postgres, Summary) => {
                "SELECT '版本' AS metric,current_setting('server_version') AS value
UNION ALL SELECT '数据库', current_database()::text
UNION ALL SELECT '当前用户',current_user::text
UNION ALL SELECT '实例启动时间',pg_postmaster_start_time()::text
UNION ALL SELECT '连接上限',current_setting('max_connections')
UNION ALL SELECT '当前会话',count(*)::text FROM pg_catalog.pg_stat_activity
UNION ALL SELECT '库大小',pg_size_pretty(pg_database_size(current_database()))
UNION ALL SELECT '时区', current_setting('TimeZone')"
            }
            (Db::Postgres, Sessions) => {
                "SELECT pid, usename::text, datname::text, state, wait_event, client_addr::text, \
                 query_start::text, query FROM pg_catalog.pg_stat_activity WHERE \
                 pid<>pg_backend_pid() AND backend_type='client backend' ORDER BY query_start DESC \
                 NULLS LAST LIMIT 2000"
            }
            (Db::Postgres, Locks) => {
                "SELECT pid,locktype,mode,granted::text,relation::regclass::text AS \
                 relation,pg_blocking_pids(pid)::text AS blockers FROM pg_catalog.pg_locks WHERE \
                 pid<>pg_backend_pid() ORDER BY granted,pid LIMIT 2000"
            }
            (Db::Postgres, Storage) => {
                "SELECT schemaname::text,relname::text,\
                 pg_size_pretty(pg_total_relation_size(relid)) AS \
                 total,pg_size_pretty(pg_indexes_size(relid)) AS indexes,n_live_tup,n_dead_tup \
                 FROM pg_catalog.pg_stat_user_tables ORDER BY pg_total_relation_size(relid) DESC \
                 LIMIT 2000"
            }
            (Db::Postgres, Settings) => {
                "SELECT name,setting,unit,context,source,short_desc FROM pg_catalog.pg_settings \
                 WHERE name NOT IN ('primary_conninfo','archive_command','restore_command') ORDER \
                 BY name"
            }
            (Db::Postgres, Status) => {
                "SELECT datname::text,numbackends,xact_commit,xact_rollback,blks_hit,blks_read,\
                 temp_bytes,deadlocks FROM pg_catalog.pg_stat_database WHERE datname IS NOT NULL \
                 ORDER BY datname LIMIT 2000"
            }
            (Db::Postgres, Indexes) => {
                "SELECT schemaname::text,relname::text,indexrelname::text,idx_scan,idx_tup_read,\
                 idx_tup_fetch,pg_size_pretty(pg_relation_size(indexrelid)) AS size FROM \
                 pg_catalog.pg_stat_user_indexes ORDER BY idx_scan DESC LIMIT 2000"
            }
            (Db::Postgres, Activity) => {
                "SELECT schemaname::text,relname::text,seq_scan,idx_scan,n_tup_ins,n_tup_upd,\
                 n_tup_del,last_analyze::text,last_autovacuum::text FROM \
                 pg_catalog.pg_stat_user_tables ORDER BY seq_scan DESC LIMIT 2000"
            }
            (Db::Postgres, Replication) => {
                "SELECT pid,application_name,client_addr::text,state,sync_state,sent_lsn::text,\
                 replay_lsn::text FROM pg_catalog.pg_stat_replication ORDER BY pid"
            }
            (Db::Mysql, Summary) => {
                "SELECT '版本' AS metric,VERSION() AS value UNION ALL SELECT '数据库',DATABASE() \
                 UNION ALL SELECT '用户',CURRENT_USER() UNION ALL SELECT \
                 '连接上限',CAST(@@max_connections AS CHAR) UNION ALL SELECT \
                 '字符集',@@character_set_connection UNION ALL SELECT \
                 '存储引擎',@@default_storage_engine UNION ALL SELECT '时区',@@time_zone"
            }
            (Db::Mysql, Sessions) => {
                "SELECT ID,USER,DB,COMMAND,TIME,STATE,HOST,INFO FROM \
                 information_schema.PROCESSLIST WHERE ID<>connection_id() ORDER BY TIME DESC LIMIT \
                 2000"
            }
            (Db::Mysql, Locks) => {
                "SELECT trx_id,trx_state,trx_started,trx_mysql_thread_id,trx_rows_locked,\
                 trx_rows_modified,trx_query FROM information_schema.innodb_trx ORDER BY \
                 trx_started LIMIT 2000"
            }
            (Db::Mysql, Storage) => {
                "SELECT TABLE_NAME,ENGINE,TABLE_ROWS,DATA_LENGTH,INDEX_LENGTH,DATA_FREE FROM \
                 information_schema.tables WHERE table_schema=database() ORDER BY DATA_LENGTH DESC \
                 LIMIT 2000"
            }
            (Db::Mysql, Settings) => {
                "SHOW GLOBAL VARIABLES WHERE Variable_name NOT LIKE '%password%' AND Variable_name \
                 NOT LIKE '%secret%' AND Variable_name NOT LIKE '%token%'"
            }
            (Db::Mysql, Status) => "SHOW GLOBAL STATUS",
            (Db::Mysql, Indexes) => {
                "SELECT table_name,index_name,seq_in_index,column_name,cardinality,index_type FROM \
                 information_schema.statistics WHERE table_schema=database() ORDER BY \
                 table_name,index_name,seq_in_index LIMIT 2000"
            }
            (Db::Mysql, Activity) => {
                "SELECT event_name,count_star,sum_rows_examined,sum_rows_sent,sum_errors,\
                 round(sum_timer_wait/1000000000,2) AS total_ms FROM \
                 performance_schema.events_statements_summary_global_by_event_name WHERE \
                 count_star>0 ORDER BY sum_timer_wait DESC LIMIT 100"
            }
            (Db::SqlServer, Summary) => {
                "SELECT @@VERSION AS server_version, DB_NAME() AS db_name, USER_NAME() AS \
                 user_name, @@SPID AS session_id"
            }
            (Db::SqlServer, Sessions) => {
                "SELECT TOP (2000) \
                 session_id,login_name,status,host_name,program_name,cpu_time,reads,writes FROM \
                 sys.dm_exec_sessions WHERE is_user_process=1 AND session_id<>@@SPID ORDER BY \
                 cpu_time DESC"
            }
            (Db::SqlServer, Locks) => {
                "SELECT TOP (2000) \
                 request_session_id,resource_type,request_mode,request_status,resource_database_id \
                 FROM sys.dm_tran_locks ORDER BY request_session_id"
            }
            (Db::SqlServer, Storage) => {
                "SELECT name,type_desc,state_desc,size*8 AS size_kib,physical_name FROM \
                 sys.database_files"
            }
            (Db::SqlServer, Settings) => {
                "SELECT name,CONVERT(nvarchar(128),value_in_use) AS active_value,description FROM \
                 sys.configurations ORDER BY name"
            }
            (Db::SqlServer, Status) => {
                "SELECT TOP (2000) counter_name,cntr_value,object_name,instance_name FROM \
                 sys.dm_os_performance_counters ORDER BY object_name,counter_name"
            }
            (Db::SqlServer, Activity) => {
                "SELECT TOP (2000) \
                 session_id,status,command,wait_type,cpu_time,total_elapsed_time,\
                 blocking_session_id FROM sys.dm_exec_requests ORDER BY total_elapsed_time DESC"
            }
            (Db::Clickhouse, Summary) => {
                "SELECT version() AS version,currentDatabase() AS db,currentUser() AS \
                 user,uptime() AS seconds"
            }
            (Db::Clickhouse, Sessions) => {
                "SELECT query_id, user,elapsed,read_rows,read_bytes,memory_usage,query FROM \
                 system.processes ORDER BY elapsed DESC LIMIT 2000"
            }
            (Db::Clickhouse, Storage) => {
                "SELECT database,table,sum(rows) AS records,sum(bytes_on_disk) AS bytes FROM \
                 system.parts WHERE active GROUP BY database,table ORDER BY bytes DESC LIMIT 2000"
            }
            (Db::Clickhouse, Settings) => {
                "SELECT name,value,changed,description FROM system.settings WHERE \
                 positionCaseInsensitive(name,'password')=0 AND \
                 positionCaseInsensitive(name,'secret')=0 ORDER BY name LIMIT 2000"
            }
            (Db::Clickhouse, Status) => {
                "SELECT metric,value,description FROM system.metrics ORDER BY metric"
            }
            (Db::Clickhouse, Activity) => {
                "SELECT event,value,description FROM system.events ORDER BY event"
            }
            (Db::Redis, Summary) => "INFO server",
            (Db::Redis, Sessions) => "CLIENT LIST",
            (Db::Redis, Storage) => "INFO memory",
            (Db::Redis, Status) => "INFO stats",
            (Db::Redis, Activity) => "INFO commandstats",
            (Db::Redis, Replication) => "INFO replication",
            (Db::MongoDb, Summary) => r#"{"buildInfo":1}"#,
            (Db::MongoDb, Storage) => r#"{"dbStats":1}"#,
            (Db::MongoDb, Status) => r#"{"serverStatus":1,"$db":"admin"}"#,
            _ => return None,
        })
    }
}

#[derive(Clone)]
pub struct Report {
    pub fields: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub when: String,
    pub elapsed: u128,
}
fn meta(v: &DbValue) -> String {
    match v {
        DbValue::Bytes(v) => String::from_utf8_lossy(v).into_owned(),
        _ => v.display(),
    }
}
impl Report {
    pub fn new(fields: Vec<String>, rows: Vec<Vec<String>>, start: Instant) -> Self {
        Self {
            fields,
            rows,
            when: chrono::Local::now().format("%H:%M:%S").to_string(),
            elapsed: start.elapsed().as_millis(),
        }
    }
    pub fn from_set(result: QueryResultSet, started: Instant) -> Self {
        let fields = result.columns.iter().map(|c| c.name.clone()).collect();
        let rows = result
            .rows
            .iter()
            .map(|r| r.iter().map(meta).collect())
            .collect();
        Self::new(fields, rows, started)
    }
    pub fn csv(&self) -> Result<String> {
        let mut writer = csv::Writer::from_writer(Vec::new());
        writer.write_record(&self.fields)?;
        for row in &self.rows {
            writer.write_record(row)?;
        }
        Ok(String::from_utf8(writer.into_inner()?)?)
    }
    pub fn statement(&self, db: &Db, index: usize, end: bool) -> Result<String> {
        let id = self
            .rows
            .get(index)
            .and_then(|row| row.first())
            .context("请选择会话")?;
        let id = id.parse::<u64>()?;
        ensure!(id > 0, "会话编号无效");
        Ok(match (db, end) {
            (Db::Postgres, true) => format!("SELECT pg_catalog.pg_terminate_backend({id});"),
            (Db::Postgres, false) => format!("SELECT pg_catalog.pg_cancel_backend({id});"),
            (Db::Mysql, true) | (Db::SqlServer, true) => format!("KILL {id};"),
            (Db::Mysql, false) => format!("KILL QUERY {id};"),
            _ => anyhow::bail!("此操作不适用于当前连接"),
        })
    }
}
pub async fn read(db: &Source, topic: Topic) -> Result<Report> {
    let started = Instant::now();
    let sql = topic.query(&db.kind).context("当前数据库不支持此指标")?;
    let set = db.rows(sql).await?;
    if db.kind == Db::Redis {
        let text = set
            .rows
            .first()
            .and_then(|r| r.first())
            .map(meta)
            .unwrap_or_default();
        if topic == Topic::Sessions {
            let keys = [
                "id", "name", "addr", "db", "age", "idle", "cmd", "user", "flags",
            ];
            let rows = text
                .lines()
                .filter(|s| !s.is_empty())
                .map(|line| {
                    let dict = line
                        .split_whitespace()
                        .filter_map(|s| s.split_once('='))
                        .collect::<std::collections::HashMap<_, _>>();
                    keys.iter()
                        .map(|k| dict.get(*k).copied().unwrap_or_default().to_owned())
                        .collect()
                })
                .collect();
            return Ok(Report::new(
                keys.iter().map(|k| k.to_string()).collect(),
                rows,
                started,
            ));
        }
        let rows = text
            .lines()
            .filter(|s| !s.starts_with('#'))
            .filter_map(|s| s.split_once(':'))
            .map(|(k, v)| vec![k.into(), v.into()])
            .collect();
        return Ok(Report::new(vec!["指标".into(), "值".into()], rows, started));
    }
    if db.kind == Db::MongoDb
        || topic == Topic::Summary && set.columns.len() > 2 && set.rows.len() == 1
    {
        let rows = set
            .columns
            .iter()
            .zip(set.rows.first().context("没有返回服务器指标")?)
            .map(|(c, v)| vec![c.name.clone(), meta(v)])
            .collect();
        return Ok(Report::new(vec!["指标".into(), "值".into()], rows, started));
    }
    Ok(Report::from_set(set, started))
}
