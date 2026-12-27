//! What the server monitor of ClickHouse shows.
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;

use super::dialect::RULES;
use crate::{
    engine::Monitor,
    i18n::tr,
    studio::{
        Source,
        monitor::{Report, Topic, not_supported},
    },
};

pub(super) struct Server;

#[async_trait]
impl Monitor for Server {
    fn topics(&self) -> &'static [(Topic, &'static str)] {
        &[
            (
                Topic::Summary,
                "SELECT (arrayJoin([('版本',version()),('数据库',currentDatabase()),('用户',\
                 currentUser()),('时区',timezone()),('运行时长',\
                 formatReadableTimeDelta(uptime()))]) AS item).1 AS metric,item.2 AS value",
            ),
            (
                Topic::Sessions,
                "SELECT query_id, user,elapsed,read_rows,read_bytes,memory_usage,query FROM \
                 system.processes ORDER BY elapsed DESC LIMIT 2000",
            ),
            (
                Topic::Storage,
                "SELECT database,table,sum(rows) AS records,sum(bytes_on_disk) AS bytes FROM \
                 system.parts WHERE active GROUP BY database,table ORDER BY bytes DESC LIMIT 2000",
            ),
            (
                Topic::Settings,
                "SELECT name,value,changed,description FROM system.settings WHERE \
                 positionCaseInsensitive(name,'password')=0 AND \
                 positionCaseInsensitive(name,'secret')=0 ORDER BY name LIMIT 2000",
            ),
            (
                Topic::Status,
                "SELECT metric,value,description FROM system.metrics ORDER BY metric",
            ),
            (
                Topic::Activity,
                "SELECT event,value,description FROM system.events ORDER BY event",
            ),
            (
                Topic::Statements,
                "SELECT normalizeQuery(query) AS statement,count() AS \
                 calls,sum(query_duration_ms) AS total_ms,round(avg(query_duration_ms),2) AS \
                 avg_ms,sum(read_rows) AS rows_read,max(memory_usage) AS \
                 peak_memory,countIf(exception_code<>0) AS errors,sum(read_bytes) AS bytes_read \
                 FROM system.query_log WHERE type<>'QueryStart' AND event_date>=today()-7 GROUP \
                 BY statement ORDER BY total_ms DESC LIMIT 200",
            ),
        ]
    }

    async fn read(&self, db: &Source, topic: Topic, sql: &str) -> Result<Report> {
        let started = Instant::now();
        if topic == Topic::Statements {
            let log = "SELECT 1 FROM system.tables WHERE database='system' AND name='query_log'";
            if db.rows(log).await?.rows.is_empty() {
                return Ok(Report::unavailable(
                    tr("尚未生成 system.query_log。请确认服务器已启用 log_queries。"),
                    started,
                ));
            }
        }
        let report = Report::of_topic(topic, db.rows(sql).await?, started);
        Ok(if topic == Topic::Sessions {
            // The driver adds a format to the end of the query.
            report.without_own("query", |query| query.starts_with(sql))
        } else {
            report
        })
    }

    fn stop(&self, session: &[String], end: bool) -> Result<String> {
        ensure!(!end, not_supported());
        let id = session.first().with_context(|| tr("请选择会话"))?;
        Ok(format!(
            "KILL QUERY WHERE query_id = {} ASYNC;",
            RULES.string(id)
        ))
    }
}
