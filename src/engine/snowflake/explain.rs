//! `EXPLAIN USING JSON`.
use anyhow::{Result, bail};

use crate::{
    db::QueryResultSet,
    engine::explain::{Explain, first_text, pretty},
    i18n::tr,
};

pub(super) struct Plan;

impl Explain for Plan {
    fn command(&self, statement: &str, analyze: bool) -> Result<String> {
        if analyze {
            bail!(tr("Snowflake 暂不支持 EXPLAIN ANALYZE"));
        }
        Ok(format!("EXPLAIN USING JSON {statement}"))
    }

    fn render(&self, results: &[QueryResultSet]) -> Option<String> {
        let raw = first_text(results)?;
        Some(pretty(&serde_json::from_str(raw).ok()?, raw))
    }
}
