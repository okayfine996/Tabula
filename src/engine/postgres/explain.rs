//! `EXPLAIN (FORMAT JSON)`.
use anyhow::Result;
use serde_json::Value;

use crate::{
    db::QueryResultSet,
    engine::explain::{Explain, first_text, pretty, value_label},
};

pub(super) struct Plan;

impl Explain for Plan {
    fn plans_writes(&self) -> bool {
        true
    }

    fn command(&self, statement: &str, analyze: bool) -> Result<String> {
        let options = if analyze {
            "ANALYZE, BUFFERS, FORMAT JSON"
        } else {
            "FORMAT JSON"
        };
        Ok(format!("EXPLAIN ({options}) {statement}"))
    }

    fn render(&self, results: &[QueryResultSet]) -> Option<String> {
        let raw = first_text(results)?;
        let json: Value = serde_json::from_str(raw).ok()?;
        let Some(plan) = json.pointer("/0/Plan") else {
            return Some(pretty(&json, raw));
        };
        let mut lines = Vec::new();
        render_node(plan, 0, &mut lines);
        Some(lines.join("\n"))
    }
}

fn render_node(node: &Value, depth: usize, lines: &mut Vec<String>) {
    let label = node
        .get("Node Type")
        .and_then(|value| value.as_str())
        .unwrap_or("Plan node");
    let relation = node
        .get("Relation Name")
        .and_then(|value| value.as_str())
        .map(|value| format!(" on {value}"))
        .unwrap_or_default();
    let cost = node
        .get("Total Cost")
        .and_then(Value::as_f64)
        .map(|value| format!(" · cost {value:.2}"))
        .unwrap_or_default();
    let rows = node
        .get("Plan Rows")
        .and_then(Value::as_u64)
        .map(|value| format!(" · rows {value}"))
        .unwrap_or_default();
    let actual = node
        .get("Actual Total Time")
        .and_then(Value::as_f64)
        .map(|value| format!(" · actual {value:.3} ms"))
        .unwrap_or_default();
    let mut line = format!(
        "{}{label}{relation}{cost}{rows}{actual}",
        "  ".repeat(depth)
    );
    for (name, caption) in [
        ("Actual Rows", "actual rows"),
        ("Actual Loops", "loops"),
        ("Index Name", "index"),
        ("Index Cond", "index condition"),
        ("Hash Cond", "hash condition"),
        ("Filter", "filter"),
        ("Rows Removed by Filter", "filtered"),
        ("Sort Method", "sort"),
        ("Sort Space Used", "sort KiB"),
        ("Shared Hit Blocks", "buffer hits"),
        ("Shared Read Blocks", "buffer reads"),
    ] {
        if let Some(v) = node.get(name).filter(|v| !v.is_null()) {
            line.push_str(&format!(" · {caption} {}", value_label(v)));
        }
    }
    lines.push(line);
    if let Some(children) = node.get("Plans").and_then(Value::as_array) {
        for child in children {
            render_node(child, depth + 1, lines);
        }
    }
}
