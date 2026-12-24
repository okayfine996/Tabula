//! `EXPLAIN FORMAT=JSON` and the statement profiler.
use anyhow::Result;
use serde_json::Value;

use crate::{
    db::QueryResultSet,
    engine::explain::{Explain, first_text, pretty, value_label},
};

/// `analyze` starts the statement that also runs the query.
pub(super) struct Plan {
    pub analyze: &'static str,
}

impl Explain for Plan {
    fn plans_writes(&self) -> bool {
        true
    }

    fn command(&self, statement: &str, analyze: bool) -> Result<String> {
        let verb = if analyze {
            self.analyze
        } else {
            "EXPLAIN FORMAT=JSON"
        };
        Ok(format!("{verb} {statement}"))
    }

    fn render(&self, results: &[QueryResultSet]) -> Option<String> {
        let raw = first_text(results)?;
        // MySQL answers `EXPLAIN ANALYZE` with a tree that is already text.
        if !raw.trim_start().starts_with(['{', '[']) {
            return Some(raw.to_owned());
        }
        let json: Value = serde_json::from_str(raw).ok()?;
        if json.get("query_block").is_none() {
            return Some(pretty(&json, raw));
        }
        let mut lines = Vec::new();
        render_node(&json, 0, &mut lines);
        Some(lines.join("\n"))
    }

    fn profile(&self, statement: &str) -> Option<String> {
        Some(format!(
            "SET profiling = 1;\n{statement};\nSHOW PROFILE CPU, BLOCK IO, CONTEXT SWITCHES;\nSET \
             profiling = 0;"
        ))
    }
}

// MariaDB reports per-loop row counts, with cumulative time in milliseconds.
fn append_runtime(node: &Value, line: &mut String) {
    for (key, label) in [
        ("r_total_time_ms", "time ms"),
        ("r_table_time_ms", "table ms"),
        ("r_rows", "actual rows"),
        ("r_loops", "loops"),
        ("r_filtered", "actual filtered %"),
    ] {
        if let Some(value) = node.get(key).filter(|v| v.is_number()) {
            line.push_str(&format!(" · {label} {}", value_label(value)));
        }
    }
}

fn render_node(node: &Value, depth: usize, lines: &mut Vec<String>) {
    if let Some(block) = node.get("query_block") {
        let cost = block
            .pointer("/cost_info/query_cost")
            .map(value_label)
            .map(|value| format!(" · cost {value}"))
            .unwrap_or_default();
        let mut line = format!("{}Query block{cost}", "  ".repeat(depth));
        append_runtime(block, &mut line);
        lines.push(line);
        render_node(block, depth + 1, lines);
        return;
    }
    if let Some(table) = node.get("table") {
        let name = table
            .get("table_name")
            .and_then(|value| value.as_str())
            .unwrap_or("table");
        let access = table
            .get("access_type")
            .and_then(|value| value.as_str())
            .unwrap_or("unknown");
        let rows = table
            .get("rows_examined_per_scan")
            .or_else(|| table.get("rows"))
            .map(value_label)
            .map(|value| format!(" · rows/scan {value}"))
            .unwrap_or_default();
        let cost = table
            .pointer("/cost_info/read_cost")
            .map(value_label)
            .map(|value| format!(" · read cost {value}"))
            .unwrap_or_default();
        let mut line = format!("{}{name} · access {access}{rows}{cost}", "  ".repeat(depth));
        for (key, label) in [
            ("key", "index"),
            ("filtered", "filtered %"),
            ("rows_produced_per_join", "join rows"),
            ("attached_condition", "condition"),
        ] {
            if let Some(value) = table.get(key) {
                line.push_str(&format!(" · {label} {}", value_label(value)))
            }
        }
        append_runtime(table, &mut line);
        lines.push(line);
        render_node(table, depth + 1, lines);
        return;
    }
    if let Some(object) = node.as_object() {
        for (key, value) in object {
            if matches!(
                key.as_str(),
                "cost_info" | "used_columns" | "attached_condition" | "possible_keys" | "ref"
            ) {
                continue;
            }
            if value.is_object() {
                let operation = match key.as_str() {
                    "ordering_operation" | "filesort" => Some("Sort"),
                    "grouping_operation" => Some("Group aggregate"),
                    "nested_loop" => Some("Nested loop"),
                    "duplicates_removal" => Some("Distinct"),
                    "union_result" => Some("Union"),
                    "materialized_from_subquery" => Some("Materialize subquery"),
                    "windowing" => Some("Window"),
                    _ => None,
                };
                if let Some(op) = operation {
                    let mut line = format!("{}{op}", "  ".repeat(depth));
                    if value.get("using_filesort").and_then(|v| v.as_bool()) == Some(true) {
                        line.push_str(" · filesort")
                    }
                    if value.get("using_temporary_table").and_then(|v| v.as_bool()) == Some(true) {
                        line.push_str(" · temporary table")
                    }
                    append_runtime(value, &mut line);
                    lines.push(line);
                }
                render_node(value, depth + usize::from(operation.is_some()), lines);
            } else if let Some(array) = value.as_array() {
                if key == "nested_loop" {
                    lines.push(format!("{}Nested loop", "  ".repeat(depth)));
                }
                for child in array {
                    render_node(child, depth + 1, lines);
                }
            }
        }
    }
}
