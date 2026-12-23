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
use crate::{
    engine::mongodb::driver::{is_write_command, parse_document, parse_value, value_json},
    i18n::tr,
};

pub mod access;
pub mod archive;
mod builder;
pub(crate) mod design;
mod documents;
mod fields;
pub(crate) mod gridfs;
mod pipeline;
pub use builder::*;
pub use documents::*;
pub use fields::*;
pub use pipeline::*;
#[cfg(test)]
mod tests;

fn database(db: &Source) -> Result<Database> {
    db.driver.mongo_database().context(tr("请先连接 MongoDB"))
}
pub fn collection(name: &str) -> Result<()> {
    ensure!(
        !name.trim().is_empty()
            && !name.contains('\0')
            && !name.contains('$')
            && !name.starts_with("system."),
        tr("请输入普通集合名称")
    );
    Ok(())
}

/// Keep narrow integers legible, preserve Int64 even if it currently fits
/// in Int32, and retain tagged non-finite doubles and all special BSON data.
pub fn editor_json(doc: &Document) -> Result<String> {
    value_json(Bson::Document(doc.clone()))
}
