//! What the server monitor of MongoDB shows.
use std::time::Instant;

use anyhow::{Result, ensure};
use async_trait::async_trait;

use crate::{
    engine::Monitor,
    i18n::tr,
    studio::{
        Source,
        monitor::{Report, Topic, not_supported, session_id},
    },
};

pub(super) struct Server;

#[async_trait]
impl Monitor for Server {
    fn topics(&self) -> &'static [(Topic, &'static str)] {
        &[
            (Topic::Summary, r#"{"buildInfo":1}"#),
            (
                Topic::Sessions,
                r#"{"aggregate":1,"pipeline":[{"$currentOp":{"allUsers":true}},{"$project":{"_id":0,"opid":1,"op":1,"ns":1,"secs_running":1,"active":1,"client":1,"appName":1,"command":1}},{"$limit":2000}],"$db":"admin"}"#,
            ),
            (Topic::Storage, r#"{"dbStats":1}"#),
            (Topic::Status, r#"{"serverStatus":1,"$db":"admin"}"#),
            (
                Topic::Statements,
                r#"{"find":"system.profile","sort":{"millis":-1},"projection":{"_id":0,"ns":1,"op":1,"millis":1,"ts":1,"docsExamined":1,"nreturned":1,"planSummary":1,"command":1},"limit":200}"#,
            ),
            (
                Topic::Replication,
                r#"{"replSetGetStatus":1,"$db":"admin"}"#,
            ),
        ]
    }

    async fn read(&self, db: &Source, topic: Topic, sql: &str) -> Result<Report> {
        let started = Instant::now();
        let set = match db.rows(sql).await {
            // 76 is NoReplicationEnabled.
            Err(error)
                if topic == Topic::Replication
                    && format!("{error:#}").contains("76 (NoReplicationEnabled)") =>
            {
                return Ok(Report::unavailable(tr("此服务器没有加入副本集。"), started));
            }
            set => set?,
        };
        match topic {
            Topic::Sessions => Ok(Report::from_set(set, started).lead_with(&[
                "opid",
                "op",
                "ns",
                "secs_running",
                "active",
                "client",
            ])),
            Topic::Statements if set.rows.is_empty() => Ok(Report::unavailable(
                tr(
                    "当前库没有分析记录。可在查询中执行 {\"profile\":1,\"slowms\":100} \
                     开启分析器。",
                ),
                started,
            )),
            Topic::Statements => Ok(Report::from_set(set, started).lead_with(&[
                "ns",
                "op",
                "millis",
                "docsExamined",
                "nreturned",
                "planSummary",
            ])),
            _ => Report::pivot(&set, started),
        }
    }

    fn stop(&self, session: &[String], end: bool) -> Result<String> {
        let id = session_id(session)?;
        ensure!(!end, not_supported());
        Ok(format!(r#"{{"killOp":1,"op":{id},"$db":"admin"}}"#))
    }
}
