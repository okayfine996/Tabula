//! What the server monitor of SQL Server shows.
use anyhow::{Result, ensure};

use crate::{
    engine::Monitor,
    studio::monitor::{Topic, not_supported, session_id},
};

pub(super) struct Server;

#[async_trait::async_trait]
impl Monitor for Server {
    fn topics(&self) -> &'static [(Topic, &'static str)] {
        &[
            (
                Topic::Summary,
                "SELECT @@VERSION AS server_version, DB_NAME() AS db_name, USER_NAME() AS \
                 user_name, @@SPID AS session_id",
            ),
            (
                Topic::Sessions,
                "SELECT TOP (2000) \
                 session_id,login_name,status,host_name,program_name,cpu_time,reads,writes FROM \
                 sys.dm_exec_sessions WHERE is_user_process=1 AND session_id<>@@SPID ORDER BY \
                 cpu_time DESC",
            ),
            (
                Topic::Locks,
                "SELECT TOP (2000) \
                 request_session_id,resource_type,request_mode,request_status,\
                 resource_database_id FROM sys.dm_tran_locks ORDER BY request_session_id",
            ),
            (
                Topic::Storage,
                "SELECT name,type_desc,state_desc,size*8 AS size_kib,physical_name FROM \
                 sys.database_files",
            ),
            (
                Topic::Settings,
                "SELECT name,CONVERT(nvarchar(128),value_in_use) AS active_value,description FROM \
                 sys.configurations ORDER BY name",
            ),
            (
                Topic::Status,
                "SELECT TOP (2000) counter_name,cntr_value,object_name,instance_name FROM \
                 sys.dm_os_performance_counters ORDER BY object_name,counter_name",
            ),
            (
                Topic::Indexes,
                "SELECT TOP (2000) s.name + N'.' + t.name AS table_name, i.name AS index_name, \
                 i.type_desc, i.is_unique, ISNULL(u.user_seeks, 0) AS seeks, ISNULL(u.user_scans, \
                 0) AS scans, ISNULL(u.user_lookups, 0) AS lookups, ISNULL(u.user_updates, 0) AS \
                 updates FROM sys.indexes i JOIN sys.tables t ON t.object_id = i.object_id JOIN \
                 sys.schemas s ON s.schema_id = t.schema_id LEFT JOIN sys.dm_db_index_usage_stats \
                 u ON u.object_id = i.object_id AND u.index_id = i.index_id AND u.database_id = \
                 DB_ID() WHERE i.name IS NOT NULL ORDER BY s.name, t.name, i.name",
            ),
            (
                Topic::Activity,
                "SELECT TOP (2000) \
                 session_id,status,command,wait_type,cpu_time,total_elapsed_time,\
                 blocking_session_id FROM sys.dm_exec_requests ORDER BY total_elapsed_time DESC",
            ),
            (
                Topic::Statements,
                "SELECT TOP (200) SUBSTRING(t.text, q.statement_start_offset / 2 + 1, (CASE \
                 q.statement_end_offset WHEN -1 THEN DATALENGTH(t.text) ELSE \
                 q.statement_end_offset END - q.statement_start_offset) / 2 + 1) AS statement, \
                 q.execution_count AS calls, q.total_elapsed_time / 1000 AS total_ms, \
                 q.total_elapsed_time / 1000 / q.execution_count AS avg_ms, q.total_worker_time / \
                 1000 AS cpu_ms, q.total_logical_reads AS logical_reads, q.total_rows AS \
                 row_count, q.last_execution_time FROM sys.dm_exec_query_stats q CROSS APPLY \
                 sys.dm_exec_sql_text(q.sql_handle) t ORDER BY q.total_elapsed_time DESC",
            ),
        ]
    }

    fn stop(&self, session: &[String], end: bool) -> Result<String> {
        let id = session_id(session)?;
        ensure!(end, not_supported());
        Ok(format!("KILL {id};"))
    }
}
