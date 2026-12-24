//! Objects of SQLite beside table columns.
use anyhow::Result;
use async_trait::async_trait;

use super::dialect::RULES;
use crate::{
    engine::{BEFORE_AND_AFTER, ObjectRules, Objects, Parts},
    studio::{
        Source,
        object::{Kind, Object},
    },
};

pub(super) struct Catalog;

static OBJECTS: ObjectRules = ObjectRules {
    timings: BEFORE_AND_AFTER,
    toggles: &[],
    refreshes: false,
    starter_columns: "id INTEGER PRIMARY KEY,\n    name TEXT NOT NULL",
    starter_suffix: "",
};

#[async_trait]
impl Objects for Catalog {
    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Table, Kind::View, Kind::Index, Kind::Trigger]
    }

    fn rules(&self) -> &'static ObjectRules {
        &OBJECTS
    }

    fn list(&self, _db: &Source, kind: Kind) -> Option<String> {
        Some(match kind {
            Kind::Trigger | Kind::Index => {
                let ty = kind.keyword().to_ascii_lowercase();
                format!(
                    "SELECT name, tbl_name, '', '', '', sql FROM main.sqlite_master WHERE \
                     type='{ty}' AND sql IS NOT NULL ORDER BY tbl_name,name"
                )
            }
            _ => return None,
        })
    }

    fn renames(&self, object: &Object) -> bool {
        object.kind == Kind::Table
    }

    fn trigger(&self, parts: &Parts<'_>) -> Result<String> {
        let Parts {
            name, table, body, ..
        } = parts;
        let table = RULES.quote(table.listed);
        let (timing, event) = (parts.timing.sql(), parts.event.sql());
        Ok(format!(
            "CREATE TRIGGER {name}\n{timing} {event} ON {table}\nFOR EACH ROW\nBEGIN\n    \
             {body};\nEND;"
        ))
    }
}
