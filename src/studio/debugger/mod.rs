//! Direct debugging of PL/pgSQL and PL/SQL routines. Only the sessions created for this
//! invocation take part. The interactive editor and pool are kept separate.

use crate::i18n::tr;

mod catalog;
pub mod evaluate;
mod plsql;
mod postgres;
mod session;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
pub use catalog::{Catalog, Language, Plan};
pub use evaluate::Watch;
pub use session::{Control, launch};
use sqlx::{PgConnection, Row};

use super::{DatabaseKind, Source, quote_identifier};

/// Whether routines of this engine can be debugged. Oracle also needs a native connection, which
/// [`catalog`] reports.
pub fn supported(kind: &DatabaseKind) -> bool {
    matches!(kind, DatabaseKind::Postgres | DatabaseKind::Oracle)
}

/// Lists the routines of the current schema.
///
/// # Errors
/// Returns an error when the catalog cannot be read or the engine has no debugger.
pub async fn catalog(db: &Source) -> Result<Catalog> {
    match db.kind {
        DatabaseKind::Postgres => catalog::catalog(db).await,
        DatabaseKind::Oracle => plsql::catalog(db).await,
        _ => anyhow::bail!(tr("此数据库不支持函数调试")),
    }
}

/// Reads the source and arguments of one routine.
///
/// # Errors
/// Returns an error when the routine is gone or cannot be read.
pub async fn plan(db: &Source, id: i64) -> Result<Plan> {
    match db.kind {
        DatabaseKind::Postgres => catalog::plan(db, id).await,
        DatabaseKind::Oracle => plsql::plan(db, id).await,
        _ => anyhow::bail!(tr("此数据库不支持函数调试")),
    }
}

fn quote(name: &str) -> String {
    quote_identifier(&DatabaseKind::Postgres, name)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    StepInto,
    StepOver,
    StepOut,
    Continue,
    Frame(i32),
    Breakpoint {
        line: i32,
        enabled: bool,
    },
    /// Pause at a breakpoint only while the expression is true. `None` always pauses.
    Condition {
        line: i32,
        expression: Option<String>,
    },
    /// Adds an expression to show at each stop, or removes it when it is already there.
    Watch(String),
    /// Sets a variable of the selected frame to an expression or a plain value.
    Assign {
        name: String,
        line: i32,
        value: String,
    },
}

#[derive(Clone, Debug)]
pub struct Variable {
    pub name: String,
    pub data_type: String,
    pub value: Option<String>,
    pub line: i32,
    pub constant: bool,
}

#[derive(Debug)]
pub struct Frame {
    pub depth: i32,
    pub name: String,
    pub line: i32,
    pub args: String,
}

#[derive(Debug)]
pub struct Stop {
    pub function: i64,
    pub line: i32,
    pub stack: Vec<Frame>,
    pub selected: i32,
    pub source: String,
    pub variables: Vec<Variable>,
    pub breakpoints: Vec<i32>,
    pub conditions: BTreeMap<i32, String>,
    pub watches: Vec<Watch>,
    /// Why the last command had no effect.
    pub note: Option<String>,
}

#[derive(Debug)]
pub enum Event {
    Paused(Stop),
    Finished(String),
    Stopped,
    Failed(String),
}

pub struct Invocation {
    pub plan: Plan,
    pub values: Vec<Option<String>>,
    pub allow_changes: bool,
    pub breakpoints: Vec<i32>,
    pub conditions: BTreeMap<i32, String>,
    pub watches: Vec<String>,
}
