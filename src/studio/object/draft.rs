use super::*;
use crate::{
    engine::{Parts, TablePart},
    i18n::tr,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Definition,
    Create,
    Drop,
    Rename,
    Execute,
    Refresh,
    Enable,
    Disable,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timing {
    Before,
    After,
    Instead,
}
impl Timing {
    pub fn choices(db: &Db) -> Vec<Self> {
        db.engine()
            .objects()
            .map(|objects| objects.rules().timings.to_vec())
            .unwrap_or_default()
    }
    pub fn sql(self) -> &'static str {
        match self {
            Self::After => "AFTER",
            Self::Before => "BEFORE",
            Self::Instead => "INSTEAD OF",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Insert,
    Update,
    Delete,
}
impl Event {
    pub const ALL: [Self; 3] = [Self::Insert, Self::Update, Self::Delete];
    pub fn sql(self) -> &'static str {
        match self {
            Self::Insert => "INSERT",
            Self::Update => "UPDATE",
            Self::Delete => "DELETE",
        }
    }
}

#[derive(Clone)]
pub struct Draft {
    pub kind: Kind,
    pub name: String,
    pub table: String,
    pub columns: Vec<String>,
    pub unique: bool,
    pub timing: Timing,
    pub event: Event,
    pub body: String,
    pub seq_start: String,
    pub seq_increment: String,
    pub seq_cycle: bool,
    pub event_schedule: String,
    pub event_enabled: bool,
}
impl Draft {
    pub fn new(kind: Kind, table: String) -> Self {
        Self {
            kind,
            name: String::new(),
            table,
            columns: vec![],
            unique: false,
            timing: Timing::After,
            event: Event::Insert,
            body: String::new(),
            seq_start: "1".into(),
            seq_increment: "1".into(),
            seq_cycle: false,
            event_schedule: "EVERY 1 DAY".into(),
            event_enabled: false,
        }
    }
    pub fn needs_table(&self) -> bool {
        matches!(
            self.kind,
            Kind::Index
                | Kind::Trigger
                | Kind::View
                | Kind::Materialized
                | Kind::Rule
                | Kind::Partition
                | Kind::Synonym
        )
    }
    pub fn body_hint(&self, db: &Db) -> Option<&'static str> {
        let own = db.engine().objects().and_then(|o| o.hint(self.kind));
        own.or_else(|| match self.kind {
            Kind::Trigger => Some(tr("触发器执行的语句，可使用当前方言的行引用")),
            Kind::Function => Some(tr("返回整数的表达式，例如 x * 2")),
            Kind::Procedure => Some(tr("存储过程主体，例如 SELECT 1")),
            Kind::Event => Some(tr("事件执行语句，可自定义调度表达式与启用状态")),
            Kind::EnumType => Some(tr(
                "枚举值列表，使用逗号或换行分隔，例如 active, pending, archived"
            )),
            Kind::Domain => Some(tr("基础类型与约束，例如 text CHECK (VALUE <> '')")),
            Kind::Composite | Kind::ObjectType => {
                Some(tr("属性列表，例如 city text, zip varchar(12)"))
            }
            Kind::Aggregate => {
                Some(tr("首行填写参数类型，其余填写选项，例如 integer 换行 \
                         SFUNC = int4pl, STYPE = integer"))
            }
            Kind::Rule => Some(tr("规则动作，例如 INSTEAD NOTHING")),
            Kind::Partition => {
                Some(tr("新增分区的范围，例如 VALUES LESS THAN (2027)。也可用 \
                         PARTITION BY … 为整张表分区"))
            }
            Kind::Tablespace => Some(tr("服务器上的空目录，例如 /data/pg_fast")),
            Kind::Package => Some(tr("公开声明，例如 FUNCTION twice(x NUMBER) RETURN NUMBER")),
            Kind::PackageBody => Some(tr(
                "实现，例如 FUNCTION twice(x NUMBER) RETURN NUMBER IS BEGIN RETURN x * 2; END"
            )),
            Kind::View | Kind::Materialized => Some(tr("可填写自定义 SELECT，留空使用所选表")),
            _ => None,
        })
    }
    pub fn sql(&self, db: &Source) -> Result<String> {
        let k = &db.kind;
        let objects = objects(k)?;
        ensure!(
            Kind::available(k).contains(&self.kind),
            tr("数据库不支持此类型")
        );
        let dest = identifier(k, &self.name)?;
        let name = if self.kind.root() {
            dest.clone()
        } else {
            db.object(self.name.trim())
        };
        let tbl = db.object(&self.table);
        let body = self.body.trim().trim_end_matches(';').trim();
        if self.needs_table()
            && self.table.is_empty()
            && (body.is_empty() || !matches!(self.kind, Kind::View | Kind::Materialized))
        {
            bail!(tr("请选择关联表"));
        }
        let parts = Parts {
            db,
            name: &name,
            short: &dest,
            raw: self.name.trim(),
            table: TablePart {
                listed: &self.table,
                name: tbl.clone(),
            },
            body,
            timing: self.timing,
            event: self.event,
        };
        let result = match self.kind {
            Kind::Table => {
                let rules = objects.rules();
                let (columns, suffix) = (rules.starter_columns, rules.starter_suffix);
                format!("CREATE TABLE {name} (\n    {columns}\n){suffix};")
            }
            Kind::Schema | Kind::Database => format!("CREATE {} {name};", self.kind.keyword()),
            Kind::Domain => {
                let body = clause(k, body)?;
                format!("CREATE DOMAIN {name} AS {body};")
            }
            Kind::Composite => {
                let body = clause(k, body)?;
                format!("CREATE TYPE {name} AS ({body});")
            }
            Kind::Aggregate => {
                let (types, options) = body.split_once('\n').context(tr("请换行填写聚合选项"))?;
                let (types, options) = (clause(k, types)?, clause(k, options)?);
                format!("CREATE AGGREGATE {name}({types}) (\n    {options}\n);")
            }
            Kind::Rule => {
                let body = clause(k, body)?;
                let event = self.event.sql();
                format!("CREATE RULE {dest} AS ON {event} TO {tbl}\n    DO {body};")
            }
            Kind::Partition => {
                let body = clause(k, body)?;
                objects.partition(&Parts { body, ..parts })?
            }
            Kind::Tablespace => {
                ensure!(!body.is_empty(), tr("请填写服务器目录"));
                format!(
                    "CREATE TABLESPACE {name} LOCATION {};",
                    text_literal(k, body)
                )
            }
            Kind::Package | Kind::PackageBody => {
                ensure!(!body.is_empty(), tr("请填写包的内容"));
                format!(
                    "CREATE {} {name} IS\n    {body};\nEND;\n/",
                    self.kind.keyword()
                )
            }
            Kind::ObjectType => {
                let body = clause(k, body)?;
                objects.object_type(&Parts { body, ..parts })?
            }
            Kind::Synonym => format!("CREATE SYNONYM {name} FOR {tbl};"),
            Kind::Extension => format!("CREATE EXTENSION IF NOT EXISTS {dest};"),
            Kind::EnumType => {
                let values: Vec<&str> = body
                    .split([',', '\n'])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                ensure!(!values.is_empty(), tr("请至少提供一个枚举值"));
                ensure!(values.len() <= 256, tr("枚举值最多 256 项"));
                let joined = values
                    .into_iter()
                    .map(|v| text_literal(k, v))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("CREATE TYPE {name} AS ENUM ({joined});")
            }
            Kind::View | Kind::Materialized => {
                let select = if body.is_empty() {
                    format!("SELECT *\nFROM {tbl}")
                } else {
                    let pieces = crate::db::sql_splitter::split_sql_with_kind(body, Some(k));
                    ensure!(
                        pieces.len() == 1
                            && !crate::db::sql_splitter::is_write_statement_with_kind(
                                body,
                                Some(k)
                            )
                            && matches!(
                                crate::db::sql_splitter::words(body)
                                    .first()
                                    .map(String::as_str),
                                Some("SELECT" | "WITH")
                            ),
                        tr("视图定义应为一个查询")
                    );
                    body.to_owned()
                };
                format!("CREATE {} {name} AS\n{select};", self.kind.keyword())
            }
            Kind::Sequence => {
                let start_str = if self.seq_start.trim().is_empty() {
                    "1"
                } else {
                    self.seq_start.trim()
                };
                let inc_str = if self.seq_increment.trim().is_empty() {
                    "1"
                } else {
                    self.seq_increment.trim()
                };
                let start = start_str.parse::<i64>().context(tr("序列起点必须是整数"))?;
                let increment = inc_str.parse::<i64>().context(tr("序列步长必须是整数"))?;
                ensure!(increment != 0, tr("序列步长不能为 0"));
                objects.sequence(&name, start, increment, self.seq_cycle)
            }
            Kind::Index => {
                ensure!(!self.columns.is_empty(), tr("请至少选择一个索引字段"));
                let columns = self
                    .columns
                    .iter()
                    .map(|c| quote(k, c))
                    .collect::<Vec<_>>()
                    .join(", ");
                let unique = if self.unique { "UNIQUE " } else { "" };
                match k.design()?.rules().index_schema {
                    // The index names the schema, and the table must not.
                    Some(_) => format!(
                        "CREATE {unique}INDEX {name}\n    ON {} ({columns});",
                        quote(k, &self.table)
                    ),
                    None => format!("CREATE {unique}INDEX {dest}\n    ON {tbl} ({columns});"),
                }
            }
            Kind::Trigger => {
                ensure!(
                    Timing::choices(k).contains(&self.timing),
                    tr("此触发时机不受支持")
                );
                ensure!(!body.is_empty(), tr("请填写触发器执行语句"));
                objects.trigger(&parts)?
            }
            Kind::Event => {
                ensure!(!body.is_empty(), tr("请输入事件执行语句"));
                let schedule = self.event_schedule.trim();
                ensure!(!schedule.is_empty(), tr("请输入事件调度表达式"));
                ensure!(schedule.len() <= 256, tr("事件调度表达式最多 256 字节"));
                ensure!(
                    !schedule.chars().any(|c| c.is_control() || c == ';'),
                    tr("事件调度表达式不能包含控制字符或分号")
                );
                let state = if self.event_enabled {
                    "ENABLE"
                } else {
                    "DISABLE"
                };
                format!(
                    "DELIMITER //\nCREATE EVENT {name}\nON SCHEDULE {schedule}\n{state}\nDO \
                     BEGIN\n    {body};\nEND//\nDELIMITER ;"
                )
            }
            Kind::Function => objects.function(&parts)?,
            Kind::Procedure => objects.procedure(&parts)?,
        };
        Ok(result)
    }
}
/// Accepts one clause of a statement. A second statement could hide behind the preview's first
/// line.
fn clause<'a>(db: &Db, text: &'a str) -> Result<&'a str> {
    let text = text.trim();
    ensure!(!text.is_empty(), tr("请填写定义内容"));
    ensure!(
        split_sql_with_kind(text, Some(db)).len() == 1 && !has_unquoted_semicolon(text),
        tr("定义内容只能是一个子句，不能包含分号")
    );
    Ok(text)
}
/// A dollar quote that does not occur in the text.
pub(crate) fn dollar(text: &str) -> String {
    for n in 0.. {
        let tag = format!("$tabula{n}$");
        if !text.contains(&tag) {
            return tag;
        }
    }
    unreachable!()
}
