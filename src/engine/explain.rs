//! How an engine shows the plan of a query.
use anyhow::Result;
use serde_json::Value;

use crate::db::{QueryResultSet, value::DbValue};

/// Execution plans of one engine.
pub trait Explain: Send + Sync {
    /// Whether a plan without `ANALYZE` leaves the data of an `INSERT`, `UPDATE` or `DELETE` alone.
    fn plans_writes(&self) -> bool {
        false
    }

    /// Whether the plan needs settings of one session, so that only the engine's own driver can
    /// read it and no bridge.
    fn needs_driver(&self) -> bool {
        false
    }

    /// The command that returns the plan. `statement` is one checked statement, or the script as
    /// it was written for an engine with its own command language.
    ///
    /// # Errors
    ///
    /// If the engine cannot show this kind of plan.
    fn command(&self, statement: &str, analyze: bool) -> Result<String>;

    /// Draws the plan as one line per step, indented by depth. `None` if the results have no plan.
    fn render(&self, results: &[QueryResultSet]) -> Option<String>;

    /// The script that runs `statement` and reports how long each stage took.
    fn profile(&self, _statement: &str) -> Option<String> {
        None
    }
}

/// A plan that arrives as text, one line in each row.
pub fn text_lines(result: &QueryResultSet) -> Option<String> {
    let lines = result
        .rows
        .iter()
        .filter_map(|row| row.first().map(DbValue::display))
        .collect::<Vec<_>>();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// A plan that arrives in the first row.
pub fn first_text(results: &[QueryResultSet]) -> Option<&str> {
    let row = results.first()?.rows.first()?;
    row.iter().find_map(|value| match value {
        DbValue::Json(value) | DbValue::Text(value) => Some(value.as_str()),
        _ => None,
    })
}

/// A plan without a known structure.
pub fn pretty(json: &Value, raw: &str) -> String {
    serde_json::to_string_pretty(json).unwrap_or_else(|_| raw.to_owned())
}

/// A value of a JSON plan on one line.
pub fn value_label(value: &Value) -> String {
    value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string())
        .replace(['\n', '\r'], " ")
}
