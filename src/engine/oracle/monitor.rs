//! What the server monitor of Oracle shows.
use anyhow::{Context, Result};

use crate::{
    engine::Monitor,
    i18n::tr,
    studio::monitor::{Topic, session_id},
};

pub(super) struct Server;

#[async_trait::async_trait]
impl Monitor for Server {
    fn topics(&self) -> &'static [(Topic, &'static str)] {
        &[
            (
                Topic::Summary,
                "SELECT INSTANCE_NAME, HOST_NAME, VERSION, STATUS, DATABASE_STATUS FROM V$INSTANCE",
            ),
            (
                Topic::Sessions,
                "SELECT SID, SERIAL#, USERNAME, STATUS, MACHINE, PROGRAM, SQL_ID FROM V$SESSION \
                 WHERE TYPE='USER' ORDER BY SID",
            ),
            (
                Topic::Locks,
                "SELECT s.SID, s.SERIAL#, s.USERNAME, o.OWNER || '.' || o.OBJECT_NAME AS OBJECT, \
                 l.LOCKED_MODE, s.BLOCKING_SESSION, s.EVENT, s.SQL_ID FROM V$LOCKED_OBJECT l JOIN \
                 V$SESSION s ON s.SID = l.SESSION_ID LEFT JOIN DBA_OBJECTS o ON o.OBJECT_ID = \
                 l.OBJECT_ID ORDER BY s.SID",
            ),
            (
                Topic::Storage,
                "SELECT TABLESPACE_NAME, FILE_NAME, BYTES, MAXBYTES, STATUS FROM DBA_DATA_FILES \
                 ORDER BY TABLESPACE_NAME",
            ),
            (
                Topic::Settings,
                "SELECT NAME, VALUE, ISDEFAULT, DESCRIPTION FROM V$PARAMETER WHERE LOWER(NAME) \
                 NOT LIKE '%password%' ORDER BY NAME",
            ),
            (
                Topic::Status,
                "SELECT NAME, VALUE FROM V$SYSSTAT ORDER BY NAME",
            ),
            (
                Topic::Statements,
                "SELECT * FROM (SELECT SQL_TEXT, EXECUTIONS, ROUND(ELAPSED_TIME / 1000, 2) AS \
                 TOTAL_MS, ROUND(ELAPSED_TIME / 1000 / GREATEST(EXECUTIONS, 1), 2) AS AVG_MS, \
                 BUFFER_GETS, ROWS_PROCESSED, DISK_READS, ROUND(CPU_TIME / 1000, 2) AS CPU_MS, \
                 PARSING_SCHEMA_NAME, SQL_ID FROM V$SQLAREA ORDER BY ELAPSED_TIME DESC) WHERE \
                 ROWNUM <= 200",
            ),
        ]
    }

    fn stop(&self, session: &[String], end: bool) -> Result<String> {
        let id = session_id(session)?;
        let serial = session
            .get(1)
            .with_context(|| tr("缺少会话序号"))?
            .parse::<u64>()?;
        Ok(if end {
            format!("ALTER SYSTEM KILL SESSION '{id},{serial}' IMMEDIATE;")
        } else {
            format!("ALTER SYSTEM CANCEL SQL '{id}, {serial}';")
        })
    }
}
