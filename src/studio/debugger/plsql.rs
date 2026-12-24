//! PL/SQL debugging with Oracle's `DBMS_DEBUG`.
//!
//! One session runs the call and a second one controls it. Both belong to this invocation only.
//! The package has no call that lists variables, so their names come from the identifiers that the
//! compiler records with `PLSCOPE_SETTINGS = 'IDENTIFIERS:ALL'`.
use std::{collections::HashMap, time::Duration};

use async_channel::{Receiver, Sender};
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

use super::{
    catalog::{Argument, Language, Routine},
    session::{Debuggee, interact},
    *,
};
use crate::{
    db::{string_literal, value::DbValue},
    engine::oracle::driver::Dedicated,
    i18n::{tf, tr},
};

const KIND: DatabaseKind = DatabaseKind::Oracle;
/// How long the server keeps an abandoned debug session.
const SERVER_TIMEOUT: u32 = 900;
const EXPRESSION_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_SOURCE: usize = 524_288;
const MAX_VARIABLES: usize = 200;
/// Calls to follow while the package of the routine initializes.
const MAX_ENTRY_CALLS: usize = 500;
/// `DBMS_DEBUG` namespaces.
const TOP_LEVEL: i32 = 1;
const PACKAGE_BODY: i32 = 2;

fn literal(text: &str) -> String {
    string_literal(&KIND, text)
}

fn name(text: &str) -> String {
    quote_identifier(&KIND, text)
}

fn cell(row: &[DbValue], index: usize) -> String {
    match row.get(index) {
        None | Some(DbValue::Null) => String::new(),
        Some(value) => value.display(),
    }
}

async fn rows(db: &Source, sql: &str) -> Result<Vec<Vec<DbValue>>> {
    let driver = db.driver.oracle().context(tr("需要 Oracle 连接"))?;
    Ok(driver.catalog_rows(sql).await?.rows.to_vec())
}

/// The type of a local variable that can hold a value of `data_type` and converts to text.
fn local_type(data_type: &str) -> Option<&'static str> {
    Some(match data_type {
        "VARCHAR2" | "VARCHAR" | "STRING" | "CHAR" | "ROWID" | "UROWID" => "VARCHAR2(32767)",
        "NVARCHAR2" | "NCHAR" => "NVARCHAR2(16383)",
        "NUMBER" | "FLOAT" | "INTEGER" | "INT" | "SMALLINT" | "DECIMAL" | "NUMERIC" | "REAL"
        | "DOUBLE PRECISION" => "NUMBER",
        "BINARY_INTEGER" | "PLS_INTEGER" | "SIMPLE_INTEGER" | "NATURAL" | "NATURALN"
        | "POSITIVE" | "POSITIVEN" | "SIGNTYPE" => "PLS_INTEGER",
        "BINARY_FLOAT" => "BINARY_FLOAT",
        "BINARY_DOUBLE" => "BINARY_DOUBLE",
        "DATE" => "DATE",
        "TIMESTAMP" => "TIMESTAMP",
        "TIMESTAMP WITH TIME ZONE" => "TIMESTAMP WITH TIME ZONE",
        "TIMESTAMP WITH LOCAL TIME ZONE" => "TIMESTAMP WITH LOCAL TIME ZONE",
        "CLOB" => "CLOB",
        "BOOLEAN" | "PL/SQL BOOLEAN" => "BOOLEAN",
        _ => return None,
    })
}

fn from_text(kind: &str, bind: usize) -> String {
    if kind == "BOOLEAN" {
        format!("CASE UPPER(:{bind}) WHEN 'TRUE' THEN TRUE WHEN 'FALSE' THEN FALSE END")
    } else {
        format!(":{bind}")
    }
}

fn to_text(kind: &str, value: &str) -> String {
    if kind == "BOOLEAN" {
        format!("CASE WHEN {value} THEN 'TRUE' WHEN NOT {value} THEN 'FALSE' END")
    } else {
        format!("SUBSTR({value}, 1, 4000)")
    }
}

/// The block that calls the routine: inputs are bound first, then one bind per output.
pub(super) fn statement(plan: &Plan) -> String {
    let mut declared = vec![];
    let mut assigned = vec![];
    let mut passed = vec![];
    let mut bind = 0;
    for (index, argument) in plan.args.iter().enumerate() {
        let local = format!("a{}", index + 1);
        if argument.output_only {
            declared.push(format!("  {local} {};", argument.cast));
        } else {
            bind += 1;
            declared.push(format!(
                "  {local} {} := {};",
                argument.cast,
                from_text(&argument.cast, bind)
            ));
        }
        passed.push(format!("{} => {local}", name(&argument.name)));
    }
    if let Some(kind) = &plan.result {
        bind += 1;
        declared.push(format!("  r {kind};"));
        assigned.push(format!("  :{bind} := {};", to_text(kind, "r")));
    }
    for (index, argument) in plan.args.iter().enumerate().filter(|(_, a)| a.output) {
        bind += 1;
        let local = format!("a{}", index + 1);
        assigned.push(format!("  :{bind} := {};", to_text(&argument.cast, &local)));
    }
    let arguments = if passed.is_empty() {
        String::new()
    } else {
        format!("({})", passed.join(", "))
    };
    let package = plan.routine.package.as_ref();
    let routine = format!(
        "{}.{}{}{arguments}",
        name(&plan.routine.schema),
        package.map_or_else(String::new, |package| format!("{}.", name(package))),
        name(&plan.routine.name)
    );
    let call = if plan.result.is_some() {
        format!("  r := {routine};")
    } else {
        format!("  {routine};")
    };
    let mut lines = vec!["DECLARE".to_owned()];
    lines.extend(declared);
    lines.push("BEGIN".into());
    lines.push(call);
    lines.extend(assigned);
    lines.push("END;".into());
    if lines.get(1).is_some_and(|line| line == "BEGIN") {
        lines.remove(0);
    }
    lines.join("\n")
}

fn outputs(plan: &Plan) -> usize {
    usize::from(plan.result.is_some()) + plan.args.iter().filter(|a| a.output).count()
}

fn owner(db: &Source) -> String {
    if db.namespace.is_empty() {
        "SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')".into()
    } else {
        literal(&db.namespace)
    }
}

/// Standalone routines and the public subprograms of packages.
const ROUTINES: &str =
    "SELECT p.OBJECT_ID, p.SUBPROGRAM_ID, p.OWNER, p.OBJECT_NAME, p.PROCEDURE_NAME, p.OVERLOAD, \
     CASE WHEN EXISTS (SELECT 1 FROM ALL_ARGUMENTS a WHERE a.OBJECT_ID = p.OBJECT_ID AND \
     a.SUBPROGRAM_ID = p.SUBPROGRAM_ID AND a.POSITION = 0 AND a.DATA_LEVEL = 0) THEN 'FUNCTION' \
     ELSE 'PROCEDURE' END FROM ALL_PROCEDURES p WHERE (p.OBJECT_TYPE IN ('FUNCTION', 'PROCEDURE') \
     OR p.OBJECT_TYPE = 'PACKAGE' AND p.PROCEDURE_NAME IS NOT NULL) AND p.PIPELINED = 'NO' AND \
     p.AGGREGATE = 'NO'";

/// Subprogram ids are small. One number then identifies the object and the subprogram.
const SUBPROGRAMS: i64 = 100_000;

fn routine(row: &[DbValue]) -> Result<Routine> {
    let object = cell(row, 3);
    let subprogram = cell(row, 4);
    let overload = cell(row, 5);
    let number: i64 = cell(row, 1).parse()?;
    ensure!((0..SUBPROGRAMS).contains(&number), tr("包内子程序过多"));
    let id = cell(row, 0)
        .parse::<i64>()?
        .checked_mul(SUBPROGRAMS)
        .and_then(|id| id.checked_add(number))
        .context(tr("对象编号超出范围"))?;
    let (package, name, signature) = if subprogram.is_empty() {
        (None, object.clone(), object)
    } else {
        let mut signature = format!("{object}.{subprogram}");
        if !overload.is_empty() {
            signature.push_str(&format!(" #{overload}"));
        }
        (Some(object), subprogram, signature)
    };
    Ok(Routine {
        id,
        package,
        signature,
        name,
        schema: cell(row, 2),
        procedure: cell(row, 6) == "PROCEDURE",
    })
}

pub(super) async fn catalog(db: &Source) -> Result<Catalog> {
    let driver = db.driver.oracle().context(tr("需要 Oracle 连接"))?;
    let (status, available) = if !driver.has_native_sessions() {
        (tr("PL/SQL 调试需要 Oracle 直连").to_owned(), false)
    } else {
        let sql = "SELECT COUNT(*) FROM SESSION_PRIVS WHERE PRIVILEGE = 'DEBUG CONNECT SESSION'";
        let granted = rows(db, sql).await?.first().map(|row| cell(row, 0));
        if granted.as_deref() == Some("0") {
            (
                tr("当前账号缺少 DEBUG CONNECT SESSION 权限，请联系管理员").to_owned(),
                false,
            )
        } else {
            ("DBMS_DEBUG".to_owned(), true)
        }
    };
    let sql = format!(
        "{ROUTINES} AND p.OWNER = {} ORDER BY p.OBJECT_NAME, p.SUBPROGRAM_ID",
        owner(db)
    );
    Ok(Catalog {
        routines: rows(db, &sql)
            .await?
            .iter()
            .map(|row| routine(row))
            .collect::<Result<_>>()?,
        status,
        available,
    })
}

async fn source(db: &Source, owner: &str, object: &str, kind: &str) -> Result<String> {
    let sql = format!(
        "SELECT TEXT FROM ALL_SOURCE WHERE OWNER = {} AND NAME = {} AND TYPE = {} ORDER BY LINE",
        literal(owner),
        literal(object),
        literal(kind)
    );
    let mut text = String::new();
    let lines = rows(db, &sql).await?;
    ensure!(lines.len() <= 20_000, tr("源码超过两万行"));
    for row in &lines {
        let line = cell(row, 0);
        text.push_str(line.trim_end_matches(['\r', '\n']));
        text.push('\n');
        ensure!(text.len() <= MAX_SOURCE, tr("源码超过 512 KiB"));
    }
    Ok(text)
}

pub(super) async fn plan(db: &Source, id: i64) -> Result<Plan> {
    let (object, subprogram) = (id.div_euclid(SUBPROGRAMS), id.rem_euclid(SUBPROGRAMS));
    let sql = format!("{ROUTINES} AND p.OBJECT_ID = {object} AND p.SUBPROGRAM_ID = {subprogram}");
    let found = rows(db, &sql).await?;
    let target = routine(
        found
            .first()
            .context(tr("对象已删除或无权访问，请刷新列表"))?,
    )?;
    let unit = Unit::of(&target);
    let (kind, compiled) = match unit.namespace {
        PACKAGE_BODY => ("PACKAGE BODY", "PACKAGE"),
        _ if target.procedure => ("PROCEDURE", "PROCEDURE"),
        _ => ("FUNCTION", "FUNCTION"),
    };
    let sql = format!(
        "SELECT o.STATUS, TO_CHAR(o.LAST_DDL_TIME, 'YYYYMMDDHH24MISS'), s.PLSQL_DEBUG, \
         s.PLSCOPE_SETTINGS FROM ALL_OBJECTS o LEFT JOIN ALL_PLSQL_OBJECT_SETTINGS s ON s.OWNER = \
         o.OWNER AND s.NAME = o.OBJECT_NAME AND s.TYPE = o.OBJECT_TYPE WHERE o.OWNER = {} AND \
         o.OBJECT_NAME = {} AND o.OBJECT_TYPE = {}",
        literal(&unit.owner),
        literal(&unit.name),
        literal(kind)
    );
    let found = rows(db, &sql).await?;
    let row = found.first().context(tr("对象没有可以调试的程序体"))?;
    let source = source(db, &unit.owner, &unit.name, kind).await?;
    ensure!(!source.is_empty(), tr("无法读取源码"));
    let mut issue = None;
    let mut compile = None;
    if cell(row, 0) != "VALID" {
        issue = Some(tr("对象有编译错误，请先修正").into());
    } else if cell(row, 2) != "TRUE" || !cell(row, 3).contains("IDENTIFIERS:ALL") {
        issue = Some(tr("需要带调试信息重新编译后才能调试").into());
        compile = Some(format!(
            "ALTER {compiled} {}.{} COMPILE DEBUG PLSCOPE_SETTINGS='IDENTIFIERS:ALL' REUSE \
             SETTINGS;",
            name(&unit.owner),
            name(&unit.name)
        ));
    }
    let sql = format!(
        "SELECT ARGUMENT_NAME, DATA_TYPE, IN_OUT, POSITION FROM ALL_ARGUMENTS WHERE OBJECT_ID = \
         {object} AND SUBPROGRAM_ID = {subprogram} AND DATA_LEVEL = 0 AND (DATA_TYPE IS NOT NULL \
         OR POSITION = 0) ORDER BY POSITION"
    );
    let mut args = vec![];
    let mut result = None;
    let mut returns = tr("过程").to_owned();
    for row in rows(db, &sql).await? {
        let data_type = cell(&row, 1);
        let local = local_type(&data_type);
        if local.is_none() {
            issue = Some(tf!(
                "暂不支持 {data_type} 类型的参数或返回值",
                "Parameters or return values of type {data_type} are not supported yet"
            ));
            compile = None;
        }
        let cast = local.unwrap_or("VARCHAR2(32767)").to_owned();
        if cell(&row, 3) == "0" {
            returns = data_type;
            result = Some(cast);
            continue;
        }
        let mode = cell(&row, 2);
        args.push(Argument {
            name: cell(&row, 0),
            data_type,
            cast,
            output_only: mode == "OUT",
            output: mode != "IN",
        });
    }
    Ok(Plan {
        language: Language::PlSql,
        routine: target,
        source,
        returns,
        issue,
        compile,
        result,
        args,
        strict: false,
        revision: cell(row, 1),
    })
}

#[derive(Clone, Debug)]
struct Unit {
    owner: String,
    name: String,
    namespace: i32,
    kind: i32,
}

impl Unit {
    fn of(routine: &Routine) -> Self {
        let (name, namespace, kind) = match &routine.package {
            Some(package) => (package, PACKAGE_BODY, 11),
            None => (
                &routine.name,
                TOP_LEVEL,
                if routine.procedure { 7 } else { 8 },
            ),
        };
        Self {
            owner: routine.schema.clone(),
            name: name.clone(),
            namespace,
            kind,
        }
    }

    fn same(&self, other: &Self) -> bool {
        (&self.owner, &self.name, self.namespace) == (&other.owner, &other.name, other.namespace)
    }

    /// `LibunitType` values of `DBMS_DEBUG`.
    fn object_type(&self) -> &'static str {
        match self.kind {
            7 => "PROCEDURE",
            8 => "FUNCTION",
            9 => "PACKAGE",
            11 => "PACKAGE BODY",
            12 => "TRIGGER",
            13 => "TYPE",
            14 => "TYPE BODY",
            _ => "",
        }
    }
}

#[derive(Clone, Debug)]
struct Identifier {
    id: i64,
    parent: i64,
    name: String,
    kind: String,
    usage: String,
    line: i32,
}

/// The variables that can be in scope at `line`, outermost first, as (name, type, line, constant).
///
/// Parameters report line 0.
fn visible(list: &[Identifier], line: i32) -> Vec<(String, String, i32, bool)> {
    let by_id = list.iter().map(|i| (i.id, i)).collect::<HashMap<_, _>>();
    let enclosing = list
        .iter()
        .filter(|i| {
            matches!(i.kind.as_str(), "FUNCTION" | "PROCEDURE")
                && i.line <= line
                && (i.usage == "DEFINITION"
                    // A standalone unit is only declared.
                    || i.usage == "DECLARATION" && i.parent == 0)
        })
        .max_by_key(|i| (i.line, i.id));
    let mut scopes = vec![0];
    let mut next = enclosing.map(|i| i.id);
    while let Some(id) = next {
        scopes.push(id);
        next = by_id
            .get(&id)
            .map(|i| i.parent)
            .filter(|parent| *parent != 0 && !scopes.contains(parent));
    }
    list.iter()
        .filter(|i| {
            i.usage == "DECLARATION"
                && i.line <= line
                && scopes.contains(&i.parent)
                && (matches!(i.kind.as_str(), "VARIABLE" | "CONSTANT" | "ITERATOR")
                    || i.kind.starts_with("FORMAL"))
        })
        .map(|i| {
            let data_type = list
                .iter()
                .find(|t| t.parent == i.id && t.usage == "REFERENCE")
                .map(|t| t.name.clone())
                .unwrap_or_else(|| match i.kind.as_str() {
                    "ITERATOR" => "PLS_INTEGER".into(),
                    _ => String::new(),
                });
            let formal = i.kind.starts_with("FORMAL");
            let constant = matches!(i.kind.as_str(), "CONSTANT" | "ITERATOR" | "FORMAL IN");
            (
                i.name.clone(),
                data_type,
                if formal { 0 } else { i.line },
                constant,
            )
        })
        .collect()
}

struct Proxy {
    db: Source,
    session: Dedicated,
    evaluator: Option<Dedicated>,
    main: (Unit, i64),
    units: Vec<Unit>,
    details: HashMap<i64, (String, Vec<Identifier>)>,
    points: BTreeMap<(i64, i32), i32>,
    paused: bool,
}

impl Proxy {
    fn unit_id(&mut self, unit: &Unit) -> i64 {
        if self.main.0.same(unit) {
            return self.main.1;
        }
        let index = self.units.iter().position(|u| u.same(unit));
        let index = index.unwrap_or_else(|| {
            self.units.push(unit.clone());
            self.units.len() - 1
        });
        // Catalog ids are positive.
        -1 - i64::try_from(index).unwrap_or(i64::MAX - 1)
    }

    fn unit(&self, id: i64) -> Option<&Unit> {
        if id == self.main.1 {
            return Some(&self.main.0);
        }
        self.units.get(usize::try_from(-1 - id).ok()?)
    }

    /// Continues the target. Returns false once it has ended.
    async fn advance(&mut self, action: &str) -> Result<bool> {
        self.paused = false;
        let sql = format!(
            "DECLARE r DBMS_DEBUG.RUNTIME_INFO; BEGIN :1 := {action}; :2 := r.TERMINATED; :3 := \
             r.REASON; END;"
        );
        let out = self.session.call(&sql, vec![], 3).await?;
        let code = |i: usize| out.get(i).cloned().flatten();
        let (status, ended, reason) = (code(0), code(1), code(2));
        // 15 and 25 report that the target has left PL/SQL.
        if ended.as_deref() == Some("1") || matches!(reason.as_deref(), Some("15" | "25")) {
            return Ok(false);
        }
        ensure!(
            status.as_deref() == Some("0"),
            tf!(
                "DBMS_DEBUG 返回错误 {}",
                "DBMS_DEBUG returned error {}",
                status.unwrap_or_default()
            )
        );
        self.paused = true;
        Ok(true)
    }

    async fn proceed(&mut self, flags: u32) -> Result<bool> {
        // 7 asks for the stack depth, breakpoint and line.
        self.advance(&format!("DBMS_DEBUG.CONTINUE(r, {flags}, 7)"))
            .await
    }

    /// The stack from the innermost frame. Leaves out the block that Tabula runs.
    async fn stack(&mut self) -> Result<Vec<(Unit, i32, String)>> {
        let out = self
            .session
            .call(
                "DECLARE t DBMS_DEBUG.BACKTRACE_TABLE; i BINARY_INTEGER; s VARCHAR2(32767); BEGIN \
                 DBMS_DEBUG.PRINT_BACKTRACE(t); i := t.LAST; WHILE i IS NOT NULL AND \
                 NVL(LENGTH(s), 0) < 30000 LOOP IF t(i).NAME IS NOT NULL THEN s := s || i || \
                 CHR(9) || t(i).NAMESPACE || CHR(9) || t(i).OWNER || CHR(9) || t(i).NAME || \
                 CHR(9) || t(i).LINE# || CHR(9) || t(i).LIBUNITTYPE || CHR(9) || \
                 t(i).ENTRYPOINTNAME || CHR(10); END IF; i := t.PRIOR(i); END LOOP; :1 := s; END;",
                vec![],
                1,
            )
            .await?;
        let text = out.into_iter().next().flatten().unwrap_or_default();
        text.lines()
            .map(|line| {
                let parts = line.split('\t').collect::<Vec<_>>();
                let [_, namespace, owner, object, at, kind, entry] = parts.as_slice() else {
                    anyhow::bail!(tr("无法读取调用栈"))
                };
                let unit = Unit {
                    owner: (*owner).into(),
                    name: (*object).into(),
                    namespace: namespace.parse()?,
                    kind: kind.parse()?,
                };
                Ok((unit, at.parse()?, (*entry).to_owned()))
            })
            .collect()
    }

    async fn load(&mut self, id: i64, unit: &Unit) -> Result<()> {
        if self.details.contains_key(&id) {
            return Ok(());
        }
        let kind = unit.object_type();
        let source = source(&self.db, &unit.owner, &unit.name, kind).await?;
        let sql = format!(
            "SELECT USAGE_ID, USAGE_CONTEXT_ID, NAME, TYPE, USAGE, LINE FROM ALL_IDENTIFIERS \
             WHERE OWNER = {} AND OBJECT_NAME = {} AND OBJECT_TYPE = {} ORDER BY USAGE_ID",
            literal(&unit.owner),
            literal(&unit.name),
            literal(kind)
        );
        let identifiers = rows(&self.db, &sql)
            .await?
            .iter()
            .map(|row| {
                Ok(Identifier {
                    id: cell(row, 0).parse()?,
                    parent: cell(row, 1).parse()?,
                    name: cell(row, 2),
                    kind: cell(row, 3),
                    usage: cell(row, 4),
                    line: cell(row, 5).parse()?,
                })
            })
            .collect::<Result<_>>()?;
        self.details.insert(id, (source, identifiers));
        Ok(())
    }

    /// Reads one variable. `None` when it is not in scope.
    async fn read(&self, unit: &Unit, frame: usize, variable: &str) -> Result<Option<Value>> {
        // Package variables are not part of a frame, so the second call names the package.
        let sql = "DECLARE p DBMS_DEBUG.PROGRAM_INFO; c BINARY_INTEGER; v VARCHAR2(4000); BEGIN c \
                   := DBMS_DEBUG.GET_VALUE(:1, TO_NUMBER(:2), v, NULL); IF c NOT IN \
                   (DBMS_DEBUG.SUCCESS, DBMS_DEBUG.ERROR_NULLVALUE, \
                   DBMS_DEBUG.ERROR_INDEXED_TABLE) AND TO_NUMBER(:3) <> 1 THEN p.NAMESPACE := \
                   TO_NUMBER(:4); p.OWNER := :5; p.NAME := :6; c := DBMS_DEBUG.GET_VALUE(:7, p, \
                   v, NULL); END IF; :8 := CASE c WHEN DBMS_DEBUG.SUCCESS THEN 'V' WHEN \
                   DBMS_DEBUG.ERROR_NULLVALUE THEN 'N' WHEN DBMS_DEBUG.ERROR_INDEXED_TABLE THEN \
                   'C' ELSE 'X' END; :9 := v; END;";
        let namespace = unit.namespace.to_string();
        let input = [
            variable,
            &frame.to_string(),
            &namespace,
            &namespace,
            &unit.owner,
            &unit.name,
            variable,
        ]
        .map(|text| Some(text.to_owned()));
        let out = self.session.call(sql, input.to_vec(), 2).await?;
        let mut out = out.into_iter();
        Ok(match out.next().flatten().as_deref() {
            Some("V") => Some(Value::Text(out.next().flatten().unwrap_or_default())),
            Some("N") => Some(Value::Null),
            Some("C") => Some(Value::Composite),
            _ => None,
        })
    }
}

enum Value {
    Text(String),
    Null,
    Composite,
}

impl Debuggee for Proxy {
    async fn snapshot(&mut self, selected: i32) -> Result<Option<Stop>> {
        let mut frames = self.stack().await?;
        // Between statements of the calling block there is nothing to show.
        while frames.is_empty() {
            if !self.proceed(0).await? {
                return Ok(None);
            }
            frames = self.stack().await?;
        }
        let (unit, line, _) = usize::try_from(selected)
            .ok()
            .and_then(|i| frames.get(i))
            .cloned()
            .context(tr("调试目标已退出调用栈"))?;
        let function = self.unit_id(&unit);
        self.load(function, &unit).await?;
        // The calling block is frame 1, and the innermost frame has the highest number.
        let frame = (frames.len() + 1).saturating_sub(usize::try_from(selected)?);
        let (source, wanted) = match self.details.get(&function) {
            Some((source, list)) => (source.clone(), visible(list, line)),
            None => (String::new(), vec![]),
        };
        let mut variables = vec![];
        for (name, data_type, declared, constant) in wanted.into_iter().take(MAX_VARIABLES) {
            let Some(value) = self.read(&unit, frame, &name).await? else {
                continue;
            };
            let (data_type, value) = match value {
                Value::Text(text) => (data_type, Some(text)),
                Value::Null => (data_type, None),
                Value::Composite => (
                    tf!("{data_type} · 集合", "{data_type} · collection"),
                    Some(tr("（未展开）").into()),
                ),
            };
            variables.push(Variable {
                name,
                data_type,
                value,
                line: declared,
                constant,
            });
        }
        let stack = frames
            .iter()
            .zip(0..)
            .map(|((unit, line, entry), depth)| Frame {
                depth,
                name: if entry.is_empty() || *entry == unit.name {
                    unit.name.clone()
                } else {
                    format!("{}.{entry}", unit.name)
                },
                line: *line,
                args: String::new(),
            })
            .collect();
        Ok(Some(Stop {
            function,
            line,
            stack,
            selected,
            source,
            variables,
            breakpoints: self
                .points
                .keys()
                .filter(|(unit, _)| *unit == function)
                .map(|(_, line)| *line)
                .collect(),
            conditions: BTreeMap::new(),
            watches: vec![],
            note: None,
        }))
    }

    async fn resume(&mut self, command: Command) -> Result<bool> {
        // break_next_line = 32, break_any_call = 12
        let flags = match command {
            Command::StepOver | Command::StepOut => 32,
            Command::StepInto => 44,
            Command::Continue => 0,
            _ => anyhow::bail!(tr("未知调试指令")),
        };
        self.proceed(flags).await
    }

    async fn select(&mut self, _frame: i32) -> Result<()> {
        Ok(())
    }

    async fn breakpoint(&mut self, function: i64, line: i32, enabled: bool) -> Result<()> {
        if !enabled {
            if let Some(number) = self.points.remove(&(function, line)) {
                let sql = format!("BEGIN :1 := DBMS_DEBUG.DELETE_BREAKPOINT({number}); END;");
                self.session.call(&sql, vec![], 1).await?;
            }
            return Ok(());
        }
        let unit = self.unit(function).context(tr("程序单元不存在"))?;
        let sql = format!(
            "DECLARE p DBMS_DEBUG.PROGRAM_INFO; BEGIN p.NAMESPACE := {}; p.OWNER := :1; p.NAME := \
             :2; :3 := DBMS_DEBUG.SET_BREAKPOINT(p, {line}, :4); END;",
            unit.namespace
        );
        let input = vec![Some(unit.owner.clone()), Some(unit.name.clone())];
        let out = self.session.call(&sql, input, 2).await?;
        let code = |i: usize| out.get(i).cloned().flatten().unwrap_or_default();
        ensure!(
            code(0) == "0",
            tf!(
                "第 {line} 行没有可执行的语句",
                "Line {line} has no executable statement"
            )
        );
        self.points.insert((function, line), code(1).parse()?);
        Ok(())
    }

    async fn assign(&mut self, frame: i32, variable: &Variable, value: &str) -> Result<()> {
        let depth = self.stack().await?.len() + 1;
        let frame = depth.saturating_sub(usize::try_from(frame)?);
        let sql = format!(
            "DECLARE t VARCHAR2(32767) := :1; BEGIN :2 := DBMS_DEBUG.SET_VALUE({frame}, t); END;"
        );
        let text = format!("{} := {value};", variable.name);
        let out = self.session.call(&sql, vec![Some(text)], 1).await?;
        ensure!(
            out.first().cloned().flatten().as_deref() == Some("0"),
            tr("无法赋值。文本需要单引号，且只能使用常量和变量")
        );
        Ok(())
    }

    async fn evaluate(
        &mut self,
        expression: &str,
        variables: &[Variable],
    ) -> Result<Option<String>> {
        evaluate::check(expression)?;
        let mut declared = String::new();
        let mut input = vec![];
        for variable in evaluate::referenced(expression, variables)? {
            let kind = local_type(&variable.data_type).with_context(|| {
                tf!(
                    "{} 的类型不能用于表达式",
                    "The type of {} cannot be used in an expression",
                    variable.name
                )
            })?;
            input.push(variable.value.clone());
            declared.push_str(&format!(
                "{} {kind} := {}; ",
                name(&variable.name),
                from_text(kind, input.len())
            ));
        }
        let evaluator = match &mut self.evaluator {
            Some(evaluator) => evaluator,
            empty => {
                let driver = self.db.driver.oracle().context(tr("需要 Oracle 连接"))?;
                empty.insert(driver.dedicated(Some(EXPRESSION_TIMEOUT)).await?)
            }
        };
        let bind = input.len() + 1;
        let block = |value: &str| format!("DECLARE {declared}BEGIN :{bind} := {value}; END;");
        // Before 23ai a Boolean has no text form, so it needs its own block.
        let text = block(&format!("SUBSTR(({expression}\n), 1, 4000)"));
        let boolean = block(&format!(
            "CASE WHEN ({expression}\n) THEN 'true' WHEN NOT ({expression}\n) THEN 'false' END"
        ));
        let mut result = Err(anyhow::anyhow!(tr("无法计算表达式")));
        for sql in [boolean, text] {
            evaluator
                .call("SET TRANSACTION READ ONLY", vec![], 0)
                .await?;
            result = evaluator.call(&sql, input.clone(), 1).await;
            evaluator.rollback().await?;
            if result.is_ok() {
                break;
            }
        }
        Ok(result
            .map_err(|error| anyhow::anyhow!("{}", error.root_cause()))?
            .into_iter()
            .next()
            .flatten())
    }

    fn condition(&self, expression: &str) -> String {
        expression.to_owned()
    }
}

/// Runs the call to its end and rolls back.
async fn invoke(target: &Dedicated, call: &Invocation) -> Result<String> {
    let plan = &call.plan;
    let result = target
        .call(&plan.statement(), call.values.clone(), outputs(plan))
        .await;
    target
        .rollback()
        .await
        .context(tr("目标事务回滚未获确认，调试连接已关闭"))?;
    let values = result.map_err(|e| {
        anyhow::anyhow!(tf!(
            "调用失败，已回滚 · {e:#}",
            "The call failed and was rolled back · {e:#}"
        ))
    })?;
    let shown = |value: &Option<String>| value.clone().unwrap_or_else(|| "NULL".into());
    let named = plan
        .args
        .iter()
        .filter(|a| a.output)
        .zip(values.iter().skip(usize::from(plan.result.is_some())))
        .map(|(argument, value)| format!("{} = {}", argument.name, shown(value)));
    let returned = plan.result.as_ref().and(values.first()).map(shown);
    let lines = returned.into_iter().chain(named).collect::<Vec<_>>();
    Ok(if lines.is_empty() {
        tr("过程执行完成").into()
    } else {
        lines.join("\n")
    })
}

async fn prepare(db: &Source, call: &Invocation) -> Result<(Proxy, Dedicated, String)> {
    session::check(db, call)?;
    let checked = plan(db, call.plan.routine.id).await?;
    ensure!(
        checked == call.plan,
        tr("函数或参数已变化，请刷新后再次确认")
    );
    let driver = db.driver.oracle().context(tr("需要 Oracle 连接"))?;
    ensure!(
        !(call.allow_changes && driver.is_read_only()?),
        tr("当前连接为只读，不能允许写入")
    );
    let (target, control) = tokio::try_join!(driver.dedicated(None), driver.dedicated(None))?;
    if !call.allow_changes {
        target.call("SET TRANSACTION READ ONLY", vec![], 0).await?;
    }
    let sql = format!(
        "DECLARE n BINARY_INTEGER; BEGIN :1 := DBMS_DEBUG.INITIALIZE(); n := \
         DBMS_DEBUG.SET_TIMEOUT({SERVER_TIMEOUT}); DBMS_DEBUG.DEBUG_ON(TRUE, FALSE); END;"
    );
    let id = target
        .call(&sql, vec![], 1)
        .await
        .context(tr("无法在目标会话开启调试"))?
        .into_iter()
        .next()
        .flatten()
        .context(tr("服务器没有返回调试会话编号"))?;
    let proxy = Proxy {
        db: db.clone(),
        session: control,
        evaluator: None,
        main: (Unit::of(&call.plan.routine), call.plan.routine.id),
        units: vec![],
        details: HashMap::new(),
        points: BTreeMap::new(),
        paused: false,
    };
    Ok((proxy, target, id))
}

impl Proxy {
    async fn control(
        &mut self,
        id: String,
        call: &Invocation,
        input: Receiver<Command>,
        output: &Sender<Event>,
    ) -> Result<()> {
        let sql = format!(
            "DECLARE n BINARY_INTEGER; BEGIN DBMS_DEBUG.ATTACH_SESSION(:1); n := \
             DBMS_DEBUG.SET_TIMEOUT({SERVER_TIMEOUT}); END;"
        );
        self.session.call(&sql, vec![Some(id)], 0).await?;
        // The target first stops in the calling block, then on entry to each subprogram. The code
        // that initializes a package runs before the routine that needs it.
        if !self.advance("DBMS_DEBUG.SYNCHRONIZE(r, 7)").await? {
            return Ok(());
        }
        let name = &call.plan.routine.name;
        for _ in 0..MAX_ENTRY_CALLS {
            if !self.proceed(12).await? {
                return Ok(());
            }
            let stack = self.stack().await?;
            if stack.first().is_some_and(|(unit, _, entry)| {
                unit.same(&self.main.0) && (unit.namespace == TOP_LEVEL || entry == name)
            }) {
                break;
            }
        }
        // One more step reaches the first line of code.
        if !self.proceed(32).await? {
            return Ok(());
        }
        interact(self, call, input, output).await
    }
}

pub(super) async fn run(
    db: &Source,
    call: Invocation,
    input: Receiver<Command>,
    output: &Sender<Event>,
    cancel: CancellationToken,
) -> Result<Event> {
    let (mut proxy, target, id) = tokio::select! {
        biased;
        () = cancel.cancelled() => return Ok(Event::Stopped),
        ready = timeout(Duration::from_secs(20), prepare(db, &call)) => {
            ready.context(tr("准备调试会话超时"))??
        }
    };
    let work = invoke(&target, &call);
    tokio::pin!(work);
    let error = tokio::select! {
        biased;
        () = cancel.cancelled() => None,
        result = &mut work => return result.map(Event::Finished),
        result = proxy.control(id, &call, input, output) => {
            if !proxy.paused
                && let Ok(done) = timeout(Duration::from_secs(3), &mut work).await
            {
                return done.map(Event::Finished);
            }
            if cancel.is_cancelled() { None } else { result.err() }
        }
        () = sleep(Duration::from_secs(14 * 60)) => {
            Some(anyhow::anyhow!(tr("调试已超时，已请求中止")))
        }
    };
    // abort_execution = 8192. Without it, a paused target would wait for the server's timeout.
    let aborted = proxy.paused
        && timeout(Duration::from_secs(3), proxy.proceed(8192))
            .await
            .is_ok_and(|result| result.is_ok());
    if !aborted {
        target.interrupt().await?;
    }
    let ended = timeout(Duration::from_secs(5), &mut work).await;
    if let Some(error) = error {
        return Err(error);
    }
    ensure!(ended.is_ok(), tr("已断开调试连接，未收到回滚确认"));
    Ok(Event::Stopped)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identifier(
        id: i64,
        parent: i64,
        name: &str,
        kind: &str,
        usage: &str,
        line: i32,
    ) -> Identifier {
        Identifier {
            id,
            parent,
            name: name.into(),
            kind: kind.into(),
            usage: usage.into(),
            line,
        }
    }

    #[test]
    fn test_should_list_variables_of_the_enclosing_subprogram() {
        let list = [
            identifier(1, 0, "PK", "PACKAGE", "DEFINITION", 1),
            identifier(2, 1, "BASE", "VARIABLE", "DECLARATION", 2),
            identifier(3, 2, "NUMBER", "NUMBER DATATYPE", "REFERENCE", 2),
            identifier(4, 1, "FIRST", "FUNCTION", "DEFINITION", 3),
            identifier(5, 4, "HIDDEN", "VARIABLE", "DECLARATION", 4),
            identifier(6, 1, "TRI", "FUNCTION", "DEFINITION", 8),
            identifier(7, 6, "X", "FORMAL IN", "DECLARATION", 8),
            identifier(8, 7, "DATE", "DATE DATATYPE", "REFERENCE", 8),
            identifier(9, 6, "I", "ITERATOR", "DECLARATION", 10),
            identifier(10, 6, "LATER", "VARIABLE", "DECLARATION", 20),
        ];
        let found = visible(&list, 10);
        assert_eq!(
            found,
            [
                ("BASE".into(), "NUMBER".into(), 2, false),
                ("X".into(), "DATE".into(), 0, true),
                ("I".into(), "PLS_INTEGER".into(), 10, true),
            ]
        );
    }

    #[test]
    fn test_should_bind_every_argument_of_the_call() {
        let argument = |name: &str, cast: &str, output_only, output| Argument {
            name: name.into(),
            data_type: cast.into(),
            cast: cast.into(),
            output_only,
            output,
        };
        let mut plan = Plan {
            language: Language::PlSql,
            routine: Routine {
                id: 1,
                package: None,
                signature: "F".into(),
                name: "F".into(),
                schema: "Q\"A".into(),
                procedure: false,
            },
            source: String::new(),
            returns: "NUMBER".into(),
            issue: None,
            compile: None,
            result: Some("NUMBER".into()),
            args: vec![
                argument("P", "BOOLEAN", false, false),
                argument("Q", "DATE", true, true),
            ],
            strict: false,
            revision: String::new(),
        };
        assert_eq!(
            statement(&plan),
            "DECLARE\n  a1 BOOLEAN := CASE UPPER(:1) WHEN 'TRUE' THEN TRUE WHEN 'FALSE' THEN \
             FALSE END;\n  a2 DATE;\n  r NUMBER;\nBEGIN\n  r := \"Q\"\"A\".\"F\"(\"P\" => a1, \
             \"Q\" => a2);\n  :2 := SUBSTR(r, 1, 4000);\n  :3 := SUBSTR(a2, 1, 4000);\nEND;"
        );
        assert!(plan.check(&[Some("yes".into())]).is_err());
        assert!(plan.check(&[Some("true".into())]).is_ok());
        plan.routine.package = Some("PK".into());
        plan.args.clear();
        plan.result = None;
        assert_eq!(statement(&plan), "BEGIN\n  \"Q\"\"A\".\"PK\".\"F\";\nEND;");
    }
}
