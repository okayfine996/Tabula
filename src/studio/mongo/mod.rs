//! Document workflows keep BSON until the point of display. No SQL quoting
//! or conversion through a rectangular grid is involved in an edit.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use futures_util::TryStreamExt;
use mongodb::{
    Database,
    bson::{self, Bson, Document, doc},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::{Source, check_cancel};
use crate::db::mongodb::{is_write_command, parse_document, parse_value};

pub mod archive;
mod builder;
mod documents;
pub use builder::*;
pub use documents::*;
#[cfg(test)]
mod tests;

fn database(db: &Source) -> Result<Database> {
    db.driver.mongo_database().context("请先连接 MongoDB")
}
pub fn collection(name: &str) -> Result<()> {
    ensure!(
        !name.trim().is_empty()
            && !name.contains('\0')
            && !name.contains('$')
            && !name.starts_with("system."),
        "请输入普通集合名称"
    );
    Ok(())
}

/// Keep narrow integers legible, preserve Int64 even if it currently fits
/// in Int32, and retain tagged non-finite doubles and all special BSON data.
pub fn editor_json(doc: &Document) -> Result<String> {
    fn shorten(v: &mut Value) {
        if let Value::Object(m) = v
            && m.len() == 1
        {
            if let Some(n) = m
                .get("$numberInt")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<i32>().ok())
            {
                *v = Value::from(n);
                return;
            }
            if let Some(n) = m
                .get("$numberDouble")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|n| n.is_finite())
            {
                *v = Value::from(n);
                return;
            }
        }
        match v {
            Value::Array(a) => a.iter_mut().for_each(shorten),
            Value::Object(map) => map.values_mut().for_each(shorten),
            _ => (),
        }
    }
    let mut json = Bson::Document(doc.clone()).into_canonical_extjson();
    shorten(&mut json);
    Ok(serde_json::to_string_pretty(&json)?)
}
