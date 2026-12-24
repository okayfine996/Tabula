//! `EXPLAIN QUERY PLAN`.
use std::collections::HashSet;

use anyhow::{Result, bail};

use crate::{
    db::{QueryResultSet, value::DbValue},
    engine::explain::Explain,
};

pub(super) struct Plan;

impl Explain for Plan {
    fn plans_writes(&self) -> bool {
        true
    }

    fn command(&self, statement: &str, analyze: bool) -> Result<String> {
        if analyze {
            bail!("SQLite does not support EXPLAIN ANALYZE");
        }
        Ok(format!("EXPLAIN QUERY PLAN {statement}"))
    }

    fn render(&self, results: &[QueryResultSet]) -> Option<String> {
        render_sqlite(results.first()?)
    }
}

fn render_sqlite(result: &QueryResultSet) -> Option<String> {
    let detail_column = result
        .columns
        .iter()
        .position(|column| column.name.eq_ignore_ascii_case("detail"))?;
    let id_column = result
        .columns
        .iter()
        .position(|column| column.name.eq_ignore_ascii_case("id"));
    let parent_column = result
        .columns
        .iter()
        .position(|column| column.name.eq_ignore_ascii_case("parent"));
    let nodes = result
        .rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let id = id_column
                .and_then(|column| row.get(column))
                .map(DbValue::display)
                .unwrap_or_else(|| index.to_string());
            let parent = parent_column
                .and_then(|column| row.get(column))
                .map(DbValue::display)
                .unwrap_or_else(|| "0".into());
            let detail = row
                .get(detail_column)
                .map(DbValue::display)
                .unwrap_or_default();
            (id, parent, detail)
        })
        .collect::<Vec<_>>();
    fn append(
        parent: &str,
        depth: usize,
        nodes: &[(String, String, String)],
        lines: &mut Vec<String>,
        visited: &mut HashSet<String>,
    ) {
        for (id, _, detail) in nodes
            .iter()
            .filter(|(_, node_parent, _)| node_parent == parent)
        {
            if !visited.insert(id.clone()) {
                continue;
            }
            lines.push(format!("{}{detail}", "  ".repeat(depth)));
            append(id, depth + 1, nodes, lines, visited);
        }
    }
    let mut lines = Vec::new();
    append("0", 0, &nodes, &mut lines, &mut HashSet::new());
    if lines.is_empty() {
        return None;
    }
    Some(lines.join("\n"))
}
