//! Direct PL/pgSQL debugging. Only the backend created for this invocation
//! gets a breakpoint. The interactive editor and pool are kept separate.
mod catalog;
mod session;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, ensure};
pub use catalog::{Catalog, Plan, catalog, plan};
pub use session::{Control, launch};
use sqlx::{PgConnection, Row};

use super::{DatabaseKind, Source, quote_identifier};

fn quote(name: &str) -> String {
    quote_identifier(&DatabaseKind::Postgres, name)
}

#[derive(Clone, Copy, Debug)]
pub enum Command {
    StepInto,
    StepOver,
    Continue,
    Frame(i32),
    Breakpoint { line: i32, enabled: bool },
}

#[derive(Debug)]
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
}
