//! `EXPLAIN PLAN` and `DBMS_XPLAN`.
use anyhow::{Result, bail};

use crate::{
    db::QueryResultSet,
    engine::explain::{Explain, text_lines},
    i18n::tr,
};

pub(super) struct Plan;

impl Explain for Plan {
    fn command(&self, statement: &str, analyze: bool) -> Result<String> {
        if analyze {
            bail!(tr("Oracle 暂不支持自动 EXPLAIN ANALYZE"));
        }
        Ok(format!(
            "EXPLAIN PLAN FOR {statement}; SELECT * FROM TABLE(DBMS_XPLAN.DISPLAY)"
        ))
    }

    /// `EXPLAIN PLAN` itself returns nothing. `DBMS_XPLAN` prints the plan afterwards.
    fn render(&self, results: &[QueryResultSet]) -> Option<String> {
        text_lines(results.last()?)
    }
}
