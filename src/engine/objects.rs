//! Views, routines, triggers and the other objects of the object browser.
//!
//! `async_trait` is used because catalogs are called through `&'static dyn Objects`.
use anyhow::{Result, bail};
use async_trait::async_trait;

use crate::{
    i18n::tr,
    studio::{
        Source,
        object::{Event, Kind, Object, Timing},
    },
};

#[derive(Debug)]
pub struct ObjectRules {
    /// When a trigger can run, starting with the usual choice.
    pub timings: &'static [Timing],
    /// Objects with a switch.
    pub toggles: &'static [Kind],
    /// A materialized view is refreshed by a command.
    pub refreshes: bool,
    /// The columns of the table that a new draft proposes, and what follows them.
    pub starter_columns: &'static str,
    pub starter_suffix: &'static str,
}

pub const BEFORE_AND_AFTER: &[Timing] = &[Timing::After, Timing::Before];

/// The table of a draft.
pub struct TablePart<'a> {
    /// As the object browser lists it.
    pub listed: &'a str,
    /// As a statement names it.
    pub name: String,
}

/// The checked parts of a draft.
pub struct Parts<'a> {
    pub db: &'a Source,
    /// The name as a statement writes it, with its namespace.
    pub name: &'a str,
    /// The name alone, quoted.
    pub short: &'a str,
    /// The name as the user wrote it.
    pub raw: &'a str,
    pub table: TablePart<'a>,
    pub body: &'a str,
    pub timing: Timing,
    pub event: Event,
}

impl Parts<'_> {
    pub fn body_or<'a>(&'a self, example: &'a str) -> &'a str {
        if self.body.is_empty() {
            example
        } else {
            self.body
        }
    }
}

/// The objects of one engine. Every statement is a draft that the user reviews.
#[async_trait]
pub trait Objects: Send + Sync {
    /// The kinds in the order of the tabs.
    fn kinds(&self) -> &'static [Kind];

    fn rules(&self) -> &'static ObjectRules;

    /// The query that lists a kind: name, parent table, namespace, arguments, summary and
    /// definition. `None` if the driver lists it.
    fn list(&self, _db: &Source, _kind: Kind) -> Option<String> {
        None
    }

    /// The object as `DROP` and `ALTER` name it.
    fn target(&self, db: &Source, object: &Object) -> String {
        object.path(db)
    }

    fn drop(&self, db: &Source, object: &Object) -> String {
        format!("DROP {} {};", object.kind.keyword(), object.target(db))
    }

    fn renames(&self, object: &Object) -> bool;

    /// Renames an object that [`Objects::renames`] accepts.
    fn rename(&self, db: &Source, object: &Object, new: &str) -> String {
        format!(
            "ALTER {} {} RENAME TO {};",
            object.kind.keyword(),
            object.target(db),
            db.kind.rules().quote(new)
        )
    }

    /// Refreshes a materialized view, for an engine with [`ObjectRules::refreshes`].
    fn refresh(&self, _db: &Source, _object: &Object) -> Option<String> {
        None
    }

    /// Sets `state`, `ENABLE` or `DISABLE`, on an object from [`ObjectRules::toggles`].
    fn toggle(&self, _db: &Source, _object: &Object, _state: &str) -> Option<String> {
        None
    }

    /// Runs a function or a procedure. `args` is checked and can be empty.
    fn call(&self, _db: &Source, _object: &Object, _args: &str) -> Option<String> {
        None
    }

    /// What to write in a new object, if the general hint does not fit.
    fn hint(&self, _kind: Kind) -> Option<&'static str> {
        None
    }

    fn sequence(&self, name: &str, start: i64, increment: i64, cycle: bool) -> String {
        let cycle = if cycle { "CYCLE" } else { "NO CYCLE" };
        format!(
            "CREATE SEQUENCE {name}\n    AS BIGINT START WITH {start} INCREMENT BY {increment} \
             {cycle};"
        )
    }

    /// Adds a partition with the clause in [`Parts::body`].
    ///
    /// # Errors
    ///
    /// If the engine has no partitions.
    fn partition(&self, _parts: &Parts<'_>) -> Result<String> {
        bail!(tr("数据库不支持此类型"))
    }

    /// # Errors
    ///
    /// If the engine has no such types, or if the definition is not valid.
    fn object_type(&self, _parts: &Parts<'_>) -> Result<String> {
        bail!(tr("数据库不支持此类型"))
    }

    /// # Errors
    ///
    /// If the engine has no triggers.
    fn trigger(&self, _parts: &Parts<'_>) -> Result<String> {
        bail!(tr("当前数据库不支持生成触发器"))
    }

    /// # Errors
    ///
    /// If Tabula does not know the syntax.
    fn function(&self, _parts: &Parts<'_>) -> Result<String> {
        bail!(tr("不支持此函数语法"))
    }

    /// # Errors
    ///
    /// If Tabula does not know the syntax.
    fn procedure(&self, _parts: &Parts<'_>) -> Result<String> {
        bail!(tr("不支持此存储过程语法"))
    }

    /// Reads the definition from the server. `None` if the list already has it.
    ///
    /// # Errors
    ///
    /// If the server does not return it.
    async fn definition(&self, _db: &Source, _object: &Object) -> Result<Option<String>> {
        Ok(None)
    }
}
