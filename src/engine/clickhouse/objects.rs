//! Objects of ClickHouse beside table columns.
use anyhow::{Context, Result};
use async_trait::async_trait;

use crate::{
    engine::{BEFORE_AND_AFTER, ObjectRules, Objects},
    i18n::tr,
    studio::{
        Source,
        object::{Kind, Object, field},
    },
};

pub(super) struct Catalog;

static OBJECTS: ObjectRules = ObjectRules {
    timings: BEFORE_AND_AFTER,
    toggles: &[],
    refreshes: false,
    starter_columns: "id UInt64,\n    name String",
    starter_suffix: " ENGINE = MergeTree ORDER BY id",
};

#[async_trait]
impl Objects for Catalog {
    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Table, Kind::View, Kind::Database]
    }

    fn rules(&self) -> &'static ObjectRules {
        &OBJECTS
    }

    fn renames(&self, object: &Object) -> bool {
        matches!(object.kind, Kind::Table | Kind::View)
    }

    fn rename(&self, db: &Source, object: &Object, new: &str) -> String {
        let new = db.object(new);
        format!("RENAME TABLE {} TO {new};", object.target(db))
    }

    async fn definition(&self, db: &Source, object: &Object) -> Result<Option<String>> {
        if object.kind != Kind::Database {
            return Ok(None);
        }
        let sql = format!("SHOW CREATE DATABASE {}", object.target(db));
        let set = db.rows(&sql).await?;
        let row = set.rows.first().context(tr("未找到数据库"))?;
        Ok(Some(field(row, 0)))
    }
}
