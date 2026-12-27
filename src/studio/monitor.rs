//! Read-only server observations. Stopping a query produces a separate
//! focused SQL draft and never runs as part of a refresh.
use std::time::Instant;

use anyhow::{Context, Result, ensure};

use super::Source;
use crate::{
    config::connection::DatabaseKind as Db,
    db::{QueryResultSet, value::DbValue},
    engine::Monitor,
    i18n::tr,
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
    Statements,
    SlowLog,
    Engine,
}

impl Topic {
    pub fn available(db: &Db) -> Vec<Self> {
        let topics = db.engine().monitor().map(Monitor::topics);
        let topics = topics.unwrap_or_default().iter().map(|(topic, _)| *topic);
        topics.chain([Self::Commands]).collect()
    }
    pub fn title(self) -> &'static str {
        match self {
            Self::Summary => tr("概览"),
            Self::Sessions => tr("活动会话"),
            Self::Locks => tr("锁与事务"),
            Self::Storage => tr("存储空间"),
            Self::Settings => tr("配置参数"),
            Self::Status => tr("运行指标"),
            Self::Indexes => tr("索引"),
            Self::Activity => tr("活动统计"),
            Self::Replication => tr("复制状态"),
            Self::Commands => tr("本地命令"),
            Self::Tables => tr("数据对象"),
            Self::Statements => tr("高耗时语句"),
            Self::SlowLog => tr("慢查询日志"),
            Self::Engine => tr("InnoDB 状态"),
        }
    }
    pub fn query(self, db: &Db) -> Option<&'static str> {
        let topics = db.engine().monitor()?.topics();
        topics
            .iter()
            .find(|(topic, _)| *topic == self)
            .map(|(_, sql)| *sql)
    }
}

#[derive(Clone)]
pub struct Report {
    pub fields: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub when: String,
    pub elapsed: u128,
    /// Why the server has nothing to show, for example because a collector is off.
    pub note: Option<&'static str>,
}
/// A value as text. Servers return some texts as bytes.
pub(crate) fn text(v: &DbValue) -> String {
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
            note: None,
        }
    }
    pub(crate) fn unavailable(note: &'static str, start: Instant) -> Self {
        Self {
            note: Some(note),
            ..Self::new(vec![], vec![], start)
        }
    }
    /// Puts the named columns first. MongoDB returns fields in alphabetical order.
    pub(crate) fn lead_with(mut self, names: &[&str]) -> Self {
        let rank = |field: &String| names.iter().position(|n| n == field).unwrap_or(names.len());
        let mut order = (0..self.fields.len()).collect::<Vec<_>>();
        order.sort_by_key(|&i| self.fields.get(i).map(rank));
        let pick = |row: &Vec<String>| {
            order
                .iter()
                .map(|&i| row.get(i).cloned().unwrap_or_default())
                .collect::<Vec<_>>()
        };
        self.rows = self.rows.iter().map(pick).collect();
        self.fields = pick(&self.fields);
        self
    }
    /// Leaves out the rows whose value in a column is the request that made this report.
    pub(crate) fn without_own(mut self, field: &str, own: impl Fn(&str) -> bool) -> Self {
        if let Some(column) = self.fields.iter().position(|name| name == field) {
            self.rows
                .retain(|row| !row.get(column).is_some_and(|value| own(value)));
        }
        self
    }
    pub fn from_set(result: QueryResultSet, started: Instant) -> Self {
        let fields = result.columns.iter().map(|c| c.name.clone()).collect();
        let rows = result
            .rows
            .iter()
            .map(|r| r.iter().map(text).collect())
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
    /// Two columns with a name and a value.
    pub(crate) fn metrics(rows: Vec<Vec<String>>, started: Instant) -> Self {
        Self::new(vec![tr("指标").into(), tr("值").into()], rows, started)
    }

    /// Shows a single wide row as one line per field.
    pub(crate) fn pivot(set: &QueryResultSet, started: Instant) -> Result<Self> {
        let row = set.rows.first().context(tr("没有返回服务器指标"))?;
        let rows = set.columns.iter().zip(row);
        let rows = rows.map(|(c, v)| vec![c.name.clone(), text(v)]).collect();
        Ok(Self::metrics(rows, started))
    }

    /// The result of the command of a topic. The metric names of a summary are translated.
    pub(crate) fn of_topic(topic: Topic, set: QueryResultSet, started: Instant) -> Self {
        let wide = topic == Topic::Summary && set.columns.len() > 2 && set.rows.len() == 1;
        if wide && let Ok(report) = Self::pivot(&set, started) {
            return report;
        }
        let mut report = Self::from_set(set, started);
        if topic == Topic::Summary && report.fields.len() == 2 {
            report.fields = vec![tr("指标").into(), tr("值").into()];
            for metric in report.rows.iter_mut().filter_map(|row| row.first_mut()) {
                *metric = tr(metric).to_owned();
            }
        }
        report
    }

    pub fn statement(&self, db: &Db, index: usize, end: bool) -> Result<String> {
        let session = self.rows.get(index).context(tr("请选择会话"))?;
        db.engine()
            .monitor()
            .with_context(not_supported)?
            .stop(session, end)
    }
}

pub(crate) fn not_supported() -> &'static str {
    tr("此操作不适用于当前连接")
}

/// The number that starts the row of a session.
pub(crate) fn session_id(session: &[String]) -> Result<u64> {
    let id = session.first().context(tr("请选择会话"))?.parse::<u64>()?;
    ensure!(id > 0, tr("会话编号无效"));
    Ok(id)
}

pub async fn read(db: &Source, topic: Topic) -> Result<Report> {
    let sql = topic
        .query(&db.kind)
        .context(tr("当前数据库不支持此指标"))?;
    db.kind
        .engine()
        .monitor()
        .context(tr("当前数据库不支持此指标"))?
        .read(db, topic, sql)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(row: &[&str]) -> Report {
        let row = row.iter().map(|s| (*s).to_owned()).collect();
        Report::new(vec![], vec![row], Instant::now())
    }

    #[test]
    fn test_should_leave_out_the_request_of_the_report() {
        let rows = ["SELECT 1", "SELECT 2 FORMAT JSON"].map(|sql| vec![sql.to_owned()]);
        let report = Report::new(vec!["query".into()], rows.to_vec(), Instant::now());
        let others = report
            .clone()
            .without_own("query", |sql| sql.starts_with("SELECT 2"));
        assert_eq!(others.rows, [["SELECT 1"]]);
        assert_eq!(report.without_own("other", |_| true).rows.len(), 2);
    }

    #[test]
    fn test_should_only_build_session_commands_from_valid_ids() -> Result<()> {
        let oracle = session(&["12", "345"]);
        assert_eq!(
            oracle.statement(&Db::Oracle, 0, true)?,
            "ALTER SYSTEM KILL SESSION '12,345' IMMEDIATE;"
        );
        assert!(
            session(&["12", "x'"])
                .statement(&Db::Oracle, 0, true)
                .is_err()
        );
        assert_eq!(
            session(&["a'b"]).statement(&Db::Clickhouse, 0, false)?,
            "KILL QUERY WHERE query_id = 'a''b' ASYNC;"
        );
        assert_eq!(
            session(&["7"]).statement(&Db::MongoDb, 0, false)?,
            r#"{"killOp":1,"op":7,"$db":"admin"}"#
        );
        assert_eq!(
            session(&["7"]).statement(&Db::Redis, 0, true)?,
            "CLIENT KILL ID 7"
        );
        assert!(
            session(&["shard:7"])
                .statement(&Db::MongoDb, 0, false)
                .is_err()
        );
        assert!(session(&["7"]).statement(&Db::Redis, 0, false).is_err());
        Ok(())
    }
}
