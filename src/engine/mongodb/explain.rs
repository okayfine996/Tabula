//! The `explain` command.
use anyhow::Result;
use serde_json::{Map, Number, Value};

use crate::{
    db::{QueryResultSet, value::DbValue},
    engine::{explain::Explain, mongodb::driver::explain_command},
};

pub(super) struct Plan;

impl Explain for Plan {
    fn command(&self, statement: &str, analyze: bool) -> Result<String> {
        explain_command(statement, analyze)
    }

    fn render(&self, results: &[QueryResultSet]) -> Option<String> {
        let result = results.first()?;
        let row = result.rows.first()?;
        let mut response = Map::new();
        for (column, value) in result.columns.iter().zip(row) {
            let value = match value {
                DbValue::Json(value) => {
                    serde_json::from_str(value).unwrap_or_else(|_| value.clone().into())
                }
                DbValue::Null => Value::Null,
                DbValue::Bool(value) => (*value).into(),
                DbValue::Int(value) => (*value).into(),
                DbValue::Float(value) => Number::from_f64(*value)
                    .map(Value::Number)
                    .unwrap_or(Value::Null),
                DbValue::Text(value) | DbValue::DateTime(value) => value.clone().into(),
                DbValue::Bytes(value) => value
                    .iter()
                    .map(|byte| Value::from(*byte))
                    .collect::<Vec<_>>()
                    .into(),
            };
            response.insert(column.name.clone(), value);
        }
        let json = Value::Object(response);
        let raw = serde_json::to_string_pretty(&json).ok()?;
        Some(render_plan(&json, &raw))
    }
}

fn render_plan(json: &Value, raw: &str) -> String {
    let mut lines = Vec::new();
    if let Some(stats) = json.get("executionStats") {
        let summary = [
            ("executionTimeMillis", "time ms"),
            ("totalDocsExamined", "docs examined"),
            ("totalKeysExamined", "keys examined"),
            ("nReturned", "returned"),
        ]
        .into_iter()
        .filter_map(|(key, label)| stats.get(key).map(|value| format!("{label} {value}")))
        .collect::<Vec<_>>();
        if !summary.is_empty() {
            lines.push(format!("Execution stats · {}", summary.join(" · ")));
        }
    }
    if let Some(stages) = json.pointer("/executionStats/executionStages") {
        render_nodes(stages, 0, &mut lines);
    } else if let Some(plan) = json.pointer("/queryPlanner/winningPlan") {
        render_nodes(plan, 0, &mut lines);
    } else {
        render_nodes(json, 0, &mut lines);
    }
    if lines.is_empty() {
        raw.to_owned()
    } else {
        lines.join("\n")
    }
}

fn render_nodes(value: &Value, depth: usize, lines: &mut Vec<String>) {
    let Some(object) = value.as_object() else {
        if let Some(array) = value.as_array() {
            for child in array {
                render_nodes(child, depth, lines);
            }
        }
        return;
    };

    if let Some(stage) = object.get("stage").and_then(Value::as_str) {
        let mut details = Vec::new();
        for key in ["indexName", "direction"] {
            if let Some(value) = object.get(key).and_then(Value::as_str) {
                details.push(format!("{key} {value}"));
            }
        }
        for key in [
            "nReturned",
            "docsExamined",
            "keysExamined",
            "executionTimeMillisEstimate",
        ] {
            if let Some(value) = object.get(key).filter(|value| !value.is_null()) {
                details.push(format!("{key} {value}"));
            }
        }
        let suffix = if details.is_empty() {
            String::new()
        } else {
            format!(" · {}", details.join(" · "))
        };
        lines.push(format!("{}{stage}{suffix}", "  ".repeat(depth)));
    }

    for key in [
        "winningPlan",
        "queryPlan",
        "queryPlanner",
        "executionStats",
        "executionStages",
        "inputStage",
        "inputStages",
        "shards",
        "stages",
        "$cursor",
    ] {
        if let Some(child) = object.get(key) {
            render_nodes(child, depth + 1, lines);
        }
    }
}
