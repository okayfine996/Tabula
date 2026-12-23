//! What the server monitor of PostgreSQL shows.
use std::time::Instant;

use anyhow::Result;
use async_trait::async_trait;

use crate::{
    engine::Monitor,
    i18n::tr,
    studio::{
        Source,
        monitor::{Report, Topic, session_id, text},
    },
};

pub(super) struct Server;

#[async_trait]
impl Monitor for Server {
    fn topics(&self) -> &'static [(Topic, &'static str)] {
        &[
            (
                Topic::Summary,
                "SELECT '版本' AS metric,current_setting('server_version') AS value
UNION ALL SELECT '数据库', current_database()::text
UNION ALL SELECT '当前用户',current_user::text
UNION ALL SELECT '实例启动时间',pg_postmaster_start_time()::text
UNION ALL SELECT '连接上限',current_setting('max_connections')
UNION ALL SELECT '当前会话',count(*)::text FROM pg_catalog.pg_stat_activity
UNION ALL SELECT '库大小',pg_size_pretty(pg_database_size(current_database()))
UNION ALL SELECT '时区', current_setting('TimeZone')",
            ),
            (
                Topic::Sessions,
                "SELECT pid, usename::text, datname::text, state, wait_event, client_addr::text, \
                 query_start::text, query FROM pg_catalog.pg_stat_activity WHERE \
                 pid<>pg_backend_pid() AND backend_type='client backend' ORDER BY query_start \
                 DESC NULLS LAST LIMIT 2000",
            ),
            (
                Topic::Locks,
                "SELECT pid,locktype,mode,granted::text,relation::regclass::text AS \
                 relation,pg_blocking_pids(pid)::text AS blockers FROM pg_catalog.pg_locks WHERE \
                 pid<>pg_backend_pid() ORDER BY granted,pid LIMIT 2000",
            ),
            (
                Topic::Storage,
                "SELECT schemaname::text,relname::text,\
                 pg_size_pretty(pg_total_relation_size(relid)) AS \
                 total,pg_size_pretty(pg_indexes_size(relid)) AS indexes,n_live_tup,n_dead_tup \
                 FROM pg_catalog.pg_stat_user_tables ORDER BY pg_total_relation_size(relid) DESC \
                 LIMIT 2000",
            ),
            (
                Topic::Settings,
                "SELECT name,setting,unit,context,source,short_desc FROM pg_catalog.pg_settings \
                 WHERE name NOT IN ('primary_conninfo','archive_command','restore_command') ORDER \
                 BY name",
            ),
            (
                Topic::Status,
                "SELECT datname::text,numbackends,xact_commit,xact_rollback,blks_hit,blks_read,\
                 temp_bytes,deadlocks FROM pg_catalog.pg_stat_database WHERE datname IS NOT NULL \
                 ORDER BY datname LIMIT 2000",
            ),
            (
                Topic::Indexes,
                "SELECT schemaname::text,relname::text,indexrelname::text,idx_scan,idx_tup_read,\
                 idx_tup_fetch,pg_size_pretty(pg_relation_size(indexrelid)) AS size FROM \
                 pg_catalog.pg_stat_user_indexes ORDER BY idx_scan DESC LIMIT 2000",
            ),
            (
                Topic::Activity,
                "SELECT schemaname::text,relname::text,seq_scan,idx_scan,n_tup_ins,n_tup_upd,\
                 n_tup_del,last_analyze::text,last_autovacuum::text FROM \
                 pg_catalog.pg_stat_user_tables ORDER BY seq_scan DESC LIMIT 2000",
            ),
            (
                Topic::Replication,
                "SELECT pid,application_name,client_addr::text,state,sync_state,sent_lsn::text,\
                 replay_lsn::text FROM pg_catalog.pg_stat_replication ORDER BY pid",
            ),
            // The extension renamed its time columns in PostgreSQL 13, so read them by name.
            (
                Topic::Statements,
                "SELECT s.query,s.calls,round(coalesce(to_jsonb(s)->>'total_exec_time',\
                 to_jsonb(s)->>'total_time')::numeric,2)::float8 AS \
                 total_ms,round(coalesce(to_jsonb(s)->>'mean_exec_time',to_jsonb(s)->>'mean_time'\
                 )::numeric,2)::float8 AS \
                 avg_ms,s.rows,s.shared_blks_hit,s.shared_blks_read,pg_get_userbyid(s.\
                 userid)::text AS username FROM pg_stat_statements s WHERE s.dbid=(SELECT oid \
                 FROM pg_catalog.pg_database WHERE datname=current_database()) ORDER BY 3 DESC \
                 LIMIT 200",
            ),
        ]
    }

    async fn read(&self, db: &Source, topic: Topic, sql: &str) -> Result<Report> {
        let started = Instant::now();
        if topic == Topic::Statements {
            return statements(db, sql, started).await;
        }
        Ok(Report::of_topic(topic, db.rows(sql).await?, started))
    }

    fn stop(&self, session: &[String], end: bool) -> Result<String> {
        let id = session_id(session)?;
        let function = if end {
            "pg_terminate_backend"
        } else {
            "pg_cancel_backend"
        };
        Ok(format!("SELECT pg_catalog.{function}({id});"))
    }
}

/// The extension can be installed in any schema, which need not be on the search path.
async fn statements(db: &Source, sql: &str, started: Instant) -> Result<Report> {
    let installed = db
        .rows(
            "SELECT n.nspname::text FROM pg_catalog.pg_extension e JOIN pg_catalog.pg_namespace n \
             ON n.oid=e.extnamespace WHERE e.extname='pg_stat_statements'",
        )
        .await?;
    let Some(schema) = installed.rows.first().and_then(|r| r.first()) else {
        return Ok(Report::unavailable(
            tr(
                "当前库未安装 pg_stat_statements。需要先将它加入 shared_preload_libraries \
                 并重启，再执行 CREATE EXTENSION。",
            ),
            started,
        ));
    };
    let view = format!(
        "FROM {}.pg_stat_statements",
        db.kind.rules().quote(&text(schema))
    );
    let set = db
        .rows(&sql.replace("FROM pg_stat_statements", &view))
        .await?;
    Ok(Report::from_set(set, started))
}
