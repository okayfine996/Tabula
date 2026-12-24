//! `EXPLAIN PLAN`.
use anyhow::Result;

use crate::{
    db::QueryResultSet,
    engine::explain::{Explain, text_lines},
};

pub(super) struct Plan;

impl Explain for Plan {
    fn command(&self, statement: &str, analyze: bool) -> Result<String> {
        let verb = if analyze {
            "EXPLAIN ANALYZE"
        } else {
            "EXPLAIN PLAN"
        };
        Ok(format!("{verb} {statement}"))
    }

    fn render(&self, results: &[QueryResultSet]) -> Option<String> {
        text_lines(results.first()?)
    }
}
