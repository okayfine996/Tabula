//! Objects of Snowflake beside table columns.
use async_trait::async_trait;

use crate::{
    engine::{BEFORE_AND_AFTER, ObjectRules, Objects},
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
    starter_columns: "id NUMBER(38, 0) AUTOINCREMENT,\n    name VARCHAR(255)",
    starter_suffix: "",
};

#[async_trait]
impl Objects for Catalog {
    fn kinds(&self) -> &'static [Kind] {
        &[
            Kind::Table,
            Kind::View,
            Kind::Function,
            Kind::Procedure,
            Kind::Sequence,
            Kind::Schema,
            Kind::Database,
        ]
    }

    fn rules(&self) -> &'static ObjectRules {
        &OBJECTS
    }

    fn list(&self, _db: &Source, kind: Kind) -> Option<String> {
        Some(match kind {
            Kind::Function => "SHOW USER FUNCTIONS".into(),
            Kind::Procedure => "SHOW USER PROCEDURES".into(),
            Kind::Sequence => "SHOW SEQUENCES".into(),
            _ => return None,
        })
    }

    fn renames(&self, object: &Object) -> bool {
        matches!(object.kind, Kind::Table | Kind::View | Kind::Sequence)
    }

    fn call(&self, db: &Source, object: &Object, args: &str) -> Option<String> {
        let target = object.path(db);
        match object.kind {
            Kind::Function => Some(format!("SELECT {target}({args});")),
            Kind::Procedure => Some(format!("CALL {target}({args});")),
            _ => None,
        }
    }

    fn sequence(&self, name: &str, start: i64, increment: i64, _cycle: bool) -> String {
        format!("CREATE SEQUENCE {name}\n    START = {start} INCREMENT = {increment};")
    }
}
