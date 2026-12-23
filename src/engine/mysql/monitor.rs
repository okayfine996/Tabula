//! What the server monitor of MySQL and MariaDB shows.
use std::time::Instant;

use anyhow::{Context, Result};
use async_trait::async_trait;

use crate::{
    engine::Monitor,
    i18n::{tf, tr},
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
                "SELECT '版本' AS metric,VERSION() AS value UNION ALL SELECT '数据库',DATABASE() \
                 UNION ALL SELECT '用户',CURRENT_USER() UNION ALL SELECT \
                 '连接上限',CAST(@@max_connections AS CHAR) UNION ALL SELECT \
                 '字符集',@@character_set_connection UNION ALL SELECT \
                 '存储引擎',@@default_storage_engine UNION ALL SELECT '时区',@@time_zone",
            ),
            (
                Topic::Sessions,
                "SELECT ID,USER,DB,COMMAND,TIME,STATE,HOST,INFO FROM \
                 information_schema.PROCESSLIST WHERE ID<>connection_id() ORDER BY TIME DESC \
                 LIMIT 2000",
            ),
            (
                Topic::Locks,
                "SELECT trx_id,trx_state,trx_started,trx_mysql_thread_id,trx_rows_locked,\
                 trx_rows_modified,trx_query FROM information_schema.innodb_trx ORDER BY \
                 trx_started LIMIT 2000",
            ),
            (
                Topic::Storage,
                "SELECT TABLE_NAME,ENGINE,TABLE_ROWS,DATA_LENGTH,INDEX_LENGTH,DATA_FREE FROM \
                 information_schema.tables WHERE table_schema=database() ORDER BY DATA_LENGTH \
                 DESC LIMIT 2000",
            ),
            (
                Topic::Settings,
                "SHOW GLOBAL VARIABLES WHERE Variable_name NOT LIKE '%password%' AND \
                 Variable_name NOT LIKE '%secret%' AND Variable_name NOT LIKE '%token%'",
            ),
            (Topic::Status, "SHOW GLOBAL STATUS"),
            (
                Topic::Indexes,
                "SELECT table_name,index_name,seq_in_index,column_name,cardinality,index_type \
                 FROM information_schema.statistics WHERE table_schema=database() ORDER BY \
                 table_name,index_name,seq_in_index LIMIT 2000",
            ),
            (
                Topic::Activity,
                "SELECT event_name,count_star,sum_rows_examined,sum_rows_sent,sum_errors,\
                 round(sum_timer_wait/1000000000,2) AS total_ms FROM \
                 performance_schema.events_statements_summary_global_by_event_name WHERE \
                 count_star>0 ORDER BY sum_timer_wait DESC LIMIT 100",
            ),
            (
                Topic::Statements,
                "SELECT DIGEST_TEXT,COUNT_STAR,ROUND(SUM_TIMER_WAIT/1000000000,2) AS \
                 total_ms,ROUND(AVG_TIMER_WAIT/1000000000,2) AS \
                 avg_ms,SUM_ROWS_EXAMINED,SUM_ROWS_SENT,SUM_NO_INDEX_USED,SCHEMA_NAME,LAST_SEEN \
                 FROM performance_schema.events_statements_summary_by_digest WHERE DIGEST_TEXT IS \
                 NOT NULL ORDER BY SUM_TIMER_WAIT DESC LIMIT 200",
            ),
            (
                Topic::SlowLog,
                "SELECT sql_text,start_time,CAST(query_time AS CHAR) AS \
                 query_time,rows_examined,rows_sent,CAST(lock_time AS CHAR) AS \
                 lock_time,user_host,db FROM mysql.slow_log ORDER BY start_time DESC LIMIT 200",
            ),
            (Topic::Replication, "SHOW REPLICA STATUS"),
            (Topic::Engine, "SHOW ENGINE INNODB STATUS"),
        ]
    }

    async fn read(&self, db: &Source, topic: Topic, sql: &str) -> Result<Report> {
        let started = Instant::now();
        match topic {
            Topic::Statements if !performance_schema(db).await? => {
                return Ok(Report::unavailable(
                    tr("服务器未开启 performance_schema，需要在配置文件中启用并重启。"),
                    started,
                ));
            }
            Topic::SlowLog => return slow_log(db, sql, started).await,
            Topic::Replication => return replicas(db, sql, started).await,
            Topic::Engine => {
                let set = db.rows(sql).await?;
                let text = set.rows.first().and_then(|r| r.last()).map(text);
                let rows = innodb_sections(&text.unwrap_or_default());
                return Ok(Report::new(
                    vec![tr("部分").into(), tr("内容").into()],
                    rows,
                    started,
                ));
            }
            _ => {}
        }
        Ok(Report::of_topic(topic, db.rows(sql).await?, started))
    }

    fn stop(&self, session: &[String], end: bool) -> Result<String> {
        let id = session_id(session)?;
        let what = if end { "" } else { "QUERY " };
        Ok(format!("KILL {what}{id};"))
    }
}

async fn performance_schema(db: &Source) -> Result<bool> {
    let set = db.rows("SELECT @@performance_schema").await?;
    Ok(set
        .rows
        .first()
        .and_then(|r| r.first())
        .map(text)
        .as_deref()
        == Some("1"))
}

async fn slow_log(db: &Source, sql: &str, started: Instant) -> Result<Report> {
    let state = db
        .rows("SELECT CAST(@@slow_query_log AS CHAR), @@log_output")
        .await?;
    let state = state.rows.first().context(tr("没有返回服务器指标"))?;
    let value = |i| state.get(i).map(text).unwrap_or_default();
    let report = Report::from_set(db.rows(sql).await?, started);
    if !report.rows.is_empty() {
        return Ok(report);
    }
    let to_table = value(1)
        .split(',')
        .any(|target| target.trim().eq_ignore_ascii_case("TABLE"));
    Ok(match (value(0) == "1", to_table) {
        (false, _) => {
            Report::unavailable(tr("慢查询日志未开启（slow_query_log = OFF）。"), started)
        }
        (true, false) => Report::unavailable(
            tr("慢查询日志写入服务器文件。将 log_output 设为 TABLE 后可在此查看。"),
            started,
        ),
        (true, true) => report,
    })
}

/// Both sides of replication: the channels this server reads and the replicas that read from it.
async fn replicas(db: &Source, sql: &str, started: Instant) -> Result<Report> {
    let set = match db.rows(sql).await {
        // Servers before MySQL 8.0.22 and MariaDB 10.5 only know the old name.
        Err(error) if format!("{error:#}").contains("1064") => db.rows("SHOW SLAVE STATUS").await?,
        set => set?,
    };
    let several = set.rows.len() > 1;
    let mut rows = vec![];
    for row in set.rows.iter() {
        let channel = set
            .columns
            .iter()
            .position(|c| ["Channel_Name", "Connection_name"].contains(&c.name.as_str()))
            .and_then(|i| row.get(i))
            .map(text)
            .unwrap_or_default();
        rows.extend(set.columns.iter().zip(row).map(|(column, value)| {
            let name = if several {
                format!("{channel} · {}", column.name)
            } else {
                column.name.clone()
            };
            vec![name, text(value)]
        }));
    }
    let readers = db
        .rows(
            "SELECT HOST,STATE FROM information_schema.PROCESSLIST WHERE COMMAND LIKE 'Binlog \
             Dump%' ORDER BY ID LIMIT 2000",
        )
        .await?;
    rows.extend(readers.rows.iter().filter_map(|row| {
        let [host, state] = row.as_slice() else {
            return None;
        };
        Some(vec![
            tf!("已连接的副本 · {}", "Connected replica · {}", text(host)),
            text(state),
        ])
    }));
    if rows.is_empty() {
        return Ok(Report::unavailable(
            tr("此服务器没有配置复制，也没有副本连接。"),
            started,
        ));
    }
    Ok(Report::metrics(rows, started))
}

/// Splits the monitor text into its titled sections. A title stands between two rules.
fn innodb_sections(text: &str) -> Vec<Vec<String>> {
    let rule = |line: &&str| line.len() >= 3 && line.bytes().all(|b| b == b'-');
    let lines = text.lines().map(str::trim_end).collect::<Vec<_>>();
    let mut sections: Vec<(String, Vec<&str>)> = vec![];
    let mut at = 0;
    while let Some(line) = lines.get(at) {
        let title = lines.get(at + 1).filter(|t| !t.is_empty() && !rule(t));
        if let Some(title) = title
            && rule(line)
            && lines.get(at + 2).is_some_and(rule)
        {
            sections.push(((*title).to_owned(), vec![]));
            at += 3;
            continue;
        }
        if let Some((_, body)) = sections.last_mut() {
            body.push(line);
        }
        at += 1;
    }
    sections
        .into_iter()
        .map(|(title, body)| vec![title, body.join("\n").trim().to_owned()])
        .filter(|row| row.last().is_some_and(|body| !body.is_empty()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_split_innodb_status_by_title() {
        let text = "\n=====\n2026 INNODB MONITOR OUTPUT\n=====\nPer second \
                    averages\n-----------------\nBACKGROUND THREAD\n-----------------\nloops: \
                    1\n------------\nTRANSACTIONS\n------------\nTrx id 3\n--------\nFILE \
                    I/O\n--------\nreads 1\n";
        let rows = innodb_sections(text);
        assert_eq!(
            rows,
            [
                ["BACKGROUND THREAD", "loops: 1"],
                ["TRANSACTIONS", "Trx id 3"],
                ["FILE I/O", "reads 1"],
            ]
        );
        assert!(innodb_sections("").is_empty());
    }
}
