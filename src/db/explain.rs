pub mod outline;
use crate::{
    config::connection::DatabaseKind,
    db::{QueryResultSet, value::DbValue},
};

pub fn explain_sql(kind: &DatabaseKind, sql: &str, analyze: bool) -> anyhow::Result<String> {
    if *kind == DatabaseKind::MongoDb {
        return super::mongodb::explain_command(sql, analyze);
    }
    let statements = super::sql_splitter::split_sql_with_kind(sql, Some(kind));
    if statements.len() != 1 {
        anyhow::bail!("Explain one SQL statement at a time");
    }
    let statement = &statements[0];
    let words = super::sql_splitter::words(statement);
    if !matches!(
        words.first().map(String::as_str),
        Some("SELECT" | "WITH" | "VALUES")
    ) || super::sql_splitter::is_write_statement_with_kind(statement, Some(kind))
    {
        anyhow::bail!("Execution plans are available for read queries only");
    }
    Ok(match (kind, analyze) {
        (DatabaseKind::Sqlite, true) => anyhow::bail!("SQLite does not support EXPLAIN ANALYZE"),
        (DatabaseKind::Sqlite, false) => format!("EXPLAIN QUERY PLAN {statement}"),
        (DatabaseKind::Postgres, false) => format!("EXPLAIN (FORMAT JSON) {statement}"),
        (DatabaseKind::Postgres, true) => {
            format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {statement}")
        }
        (DatabaseKind::Mysql, false) => format!("EXPLAIN FORMAT=JSON {statement}"),
        (DatabaseKind::Mysql, true) => format!("EXPLAIN ANALYZE {statement}"),
        (DatabaseKind::Clickhouse, false) => format!("EXPLAIN PLAN {statement}"),
        (DatabaseKind::Clickhouse, true) => format!("EXPLAIN ANALYZE {statement}"),
        (DatabaseKind::Odbc, _) => anyhow::bail!("请按 ODBC 数据源的 SQL 方言手动查询执行计划"),
        (DatabaseKind::Redis, _) => anyhow::bail!("Redis does not support SQL execution plans"),
        (DatabaseKind::SqlServer, false) => {
            format!("SET SHOWPLAN_XML ON; {statement}; SET SHOWPLAN_XML OFF")
        }
        (DatabaseKind::SqlServer, true) => {
            format!("SET STATISTICS XML ON; {statement}; SET STATISTICS XML OFF")
        }
        (DatabaseKind::MongoDb, _) => unreachable!("MongoDB commands were handled above"),
    })
}

pub fn render_plan(kind: &DatabaseKind, results: &[QueryResultSet]) -> Option<String> {
    let result = results.first()?;
    if *kind == DatabaseKind::Sqlite {
        return render_sqlite(result);
    }
    if *kind == DatabaseKind::Clickhouse {
        let lines = result
            .rows
            .iter()
            .filter_map(|row| row.first().map(DbValue::display))
            .collect::<Vec<_>>();
        return (!lines.is_empty()).then(|| lines.join("\n"));
    }
    if *kind == DatabaseKind::SqlServer {
        for result in results {
            for value in result.rows.iter().flat_map(|row| row.iter()) {
                if let DbValue::Text(xml) | DbValue::Json(xml) = value
                    && (xml.contains("<ShowPlanXML") || xml.contains("<StmtSimple"))
                {
                    return render_sqlserver_xml(xml);
                }
            }
        }
        return None;
    }
    if *kind == DatabaseKind::MongoDb {
        let row = result.rows.first()?;
        let mut response = serde_json::Map::new();
        for (column, value) in result.columns.iter().zip(row) {
            let value = match value {
                DbValue::Json(value) => {
                    serde_json::from_str(value).unwrap_or_else(|_| value.clone().into())
                }
                DbValue::Null => serde_json::Value::Null,
                DbValue::Bool(value) => (*value).into(),
                DbValue::Int(value) => (*value).into(),
                DbValue::Float(value) => serde_json::Number::from_f64(*value)
                    .map(serde_json::Value::Number)
                    .unwrap_or(serde_json::Value::Null),
                DbValue::Text(value) | DbValue::DateTime(value) => value.clone().into(),
                DbValue::Bytes(value) => value
                    .iter()
                    .map(|byte| serde_json::Value::from(*byte))
                    .collect::<Vec<_>>()
                    .into(),
            };
            response.insert(column.name.clone(), value);
        }
        let json = serde_json::Value::Object(response);
        let raw = serde_json::to_string_pretty(&json).ok()?;
        return Some(render_mongodb_plan(&json, &raw));
    }
    let raw = result.rows.first()?.iter().find_map(|value| match value {
        DbValue::Json(value) | DbValue::Text(value) => Some(value.as_str()),
        _ => None,
    })?;
    if *kind == DatabaseKind::Mysql
        && !raw.trim_start().starts_with('{')
        && !raw.trim_start().starts_with('[')
    {
        return Some(raw.to_owned());
    }
    let json: serde_json::Value = serde_json::from_str(raw).ok()?;
    let mut lines = Vec::new();
    if let Some(plan) = json
        .as_array()
        .and_then(|items| items.first())
        .and_then(|item| item.get("Plan"))
    {
        render_postgres_node(plan, 0, &mut lines);
    } else if json.get("query_block").is_some() {
        render_mysql_node(&json, 0, &mut lines);
    } else {
        return Some(serde_json::to_string_pretty(&json).unwrap_or_else(|_| raw.to_owned()));
    }
    Some(lines.join("\n"))
}

fn render_mongodb_plan(json: &serde_json::Value, raw: &str) -> String {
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
        render_mongodb_plan_nodes(stages, 0, &mut lines);
    } else if let Some(plan) = json.pointer("/queryPlanner/winningPlan") {
        render_mongodb_plan_nodes(plan, 0, &mut lines);
    } else {
        render_mongodb_plan_nodes(json, 0, &mut lines);
    }
    if lines.is_empty() {
        raw.to_owned()
    } else {
        lines.join("\n")
    }
}

fn render_postgres_node(node: &serde_json::Value, depth: usize, lines: &mut Vec<String>) {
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
        .and_then(serde_json::Value::as_f64)
        .map(|value| format!(" · cost {value:.2}"))
        .unwrap_or_default();
    let rows = node
        .get("Plan Rows")
        .and_then(serde_json::Value::as_u64)
        .map(|value| format!(" · rows {value}"))
        .unwrap_or_default();
    let actual = node
        .get("Actual Total Time")
        .and_then(serde_json::Value::as_f64)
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
    if let Some(children) = node.get("Plans").and_then(serde_json::Value::as_array) {
        for child in children {
            render_postgres_node(child, depth + 1, lines);
        }
    }
}

fn render_mysql_node(node: &serde_json::Value, depth: usize, lines: &mut Vec<String>) {
    if let Some(block) = node.get("query_block") {
        let cost = block
            .pointer("/cost_info/query_cost")
            .map(value_label)
            .map(|value| format!(" · cost {value}"))
            .unwrap_or_default();
        lines.push(format!("{}Query block{cost}", "  ".repeat(depth)));
        render_mysql_node(block, depth + 1, lines);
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
        lines.push(line);
        render_mysql_node(table, depth + 1, lines);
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
                    lines.push(line);
                }
                render_mysql_node(value, depth + usize::from(operation.is_some()), lines);
            } else if let Some(array) = value.as_array() {
                if key == "nested_loop" {
                    lines.push(format!("{}Nested loop", "  ".repeat(depth)));
                }
                for child in array {
                    render_mysql_node(child, depth + 1, lines);
                }
            }
        }
    }
}

fn value_label(value: &serde_json::Value) -> String {
    value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string())
        .replace(['\n', '\r'], " ")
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
        visited: &mut std::collections::HashSet<String>,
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
    append(
        "0",
        0,
        &nodes,
        &mut lines,
        &mut std::collections::HashSet::new(),
    );
    if lines.is_empty() {
        return None;
    }
    Some(lines.join("\n"))
}

pub fn is_expensive_scan(line: &str) -> bool {
    let line = line.to_ascii_lowercase();
    if line.trim_start().starts_with("scan ")
        && (line.contains("using index ")
            || line.contains("using covering index ")
            || line.contains("constant row"))
    {
        return false;
    }
    line.contains("seq scan")
        || line.contains("full table scan")
        || line.contains("access all")
        || line.trim_start().starts_with("scan ")
        || line.contains("table scan")
        || line.contains("clustered index scan")
        || line.contains("collscan")
}

fn render_sqlserver_xml(xml: &str) -> Option<String> {
    let tags = regex::Regex::new(r"(?s)</?RelOp\b[^>]*>").ok()?;
    let mut depth = 0_usize;
    let mut lines = Vec::new();
    for tag in tags.find_iter(xml).map(|matched| matched.as_str()) {
        if tag.starts_with("</") {
            depth = depth.saturating_sub(1);
            continue;
        }
        let physical = xml_attribute(tag, "PhysicalOp").unwrap_or("RelOp");
        let logical = xml_attribute(tag, "LogicalOp");
        let mut details = Vec::new();
        for (key, label) in [
            ("EstimateRows", "estimated rows"),
            ("EstimatedTotalSubtreeCost", "cost"),
        ] {
            if let Some(value) = xml_attribute(tag, key) {
                details.push(format!("{label} {value}"));
            }
        }
        let logical = logical.map_or_else(String::new, |value| format!(" · {value}"));
        let details = if details.is_empty() {
            String::new()
        } else {
            format!(" · {}", details.join(" · "))
        };
        lines.push(format!(
            "{}{physical}{logical}{details}",
            "  ".repeat(depth)
        ));
        if !tag.ends_with("/>") {
            depth = depth.saturating_add(1);
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn xml_attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let marker = format!("{name}=\"");
    tag.split_once(&marker)?
        .1
        .split_once('"')
        .map(|(value, _)| value)
}

fn render_mongodb_plan_nodes(value: &serde_json::Value, depth: usize, lines: &mut Vec<String>) {
    let Some(object) = value.as_object() else {
        if let Some(array) = value.as_array() {
            for child in array {
                render_mongodb_plan_nodes(child, depth, lines);
            }
        }
        return;
    };

    if let Some(stage) = object.get("stage").and_then(serde_json::Value::as_str) {
        let mut details = Vec::new();
        for key in ["indexName", "direction"] {
            if let Some(value) = object.get(key).and_then(serde_json::Value::as_str) {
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
            render_mongodb_plan_nodes(child, depth + 1, lines);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::db::Column;

    fn result(column: &str, value: DbValue) -> QueryResultSet {
        QueryResultSet {
            columns: vec![Column {
                name: column.into(),
            }],
            rows: Arc::new(vec![vec![value]]),
            affected_rows: 0,
        }
    }

    #[test]
    fn explains_only_one_read_statement_and_rejects_analyze_on_sqlite() {
        assert_eq!(
            explain_sql(&DatabaseKind::Postgres, "SELECT 1", true).unwrap(),
            "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT 1"
        );
        assert!(explain_sql(&DatabaseKind::Postgres, "SELECT 1; SELECT 2", false).is_err());
        assert!(explain_sql(&DatabaseKind::Postgres, "DELETE FROM users", false).is_err());
        assert!(explain_sql(&DatabaseKind::Sqlite, "SELECT 1", true).is_err());
    }

    #[test]
    fn postgres_json_plan_renders_tree_cost_rows_and_actual_time() {
        let plan = serde_json::json!([{
            "Plan": {
                "Node Type": "Hash Join",
                "Total Cost": 12.5,
                "Plan Rows": 7,
                "Actual Total Time": 0.75,
                "Plans": [{
                    "Node Type": "Seq Scan",
                    "Relation Name": "users",
                    "Total Cost": 4.0,
                    "Plan Rows": 7
                }]
            }
        }]);
        let output = render_plan(
            &DatabaseKind::Postgres,
            &[result("QUERY PLAN", DbValue::Json(plan.to_string()))],
        )
        .unwrap();

        assert!(output.contains("Hash Join · cost 12.50 · rows 7 · actual 0.750 ms"));
        assert!(output.contains("  Seq Scan on users · cost 4.00 · rows 7"));
        assert!(is_expensive_scan("  Seq Scan on users"));
    }

    #[test]
    fn mysql_and_sqlite_plans_keep_access_details_and_scan_detection() {
        let plan = serde_json::json!({
            "query_block": {
                "cost_info": { "query_cost": "2.0" },
                "table": {
                    "table_name": "users",
                    "access_type": "ALL",
                    "rows_examined_per_scan": 12
                }
            }
        });
        let mysql = render_plan(
            &DatabaseKind::Mysql,
            &[result("EXPLAIN", DbValue::Json(plan.to_string()))],
        )
        .unwrap();
        assert!(mysql.contains("users · access ALL · rows/scan 12"));
        assert!(mysql.contains("Query block · cost 2.0"));
        assert!(is_expensive_scan("users · access ALL"));

        let sqlite = QueryResultSet {
            columns: vec![
                Column { name: "id".into() },
                Column {
                    name: "parent".into(),
                },
                Column {
                    name: "detail".into(),
                },
            ],
            rows: Arc::new(vec![
                vec![
                    DbValue::Int(0),
                    DbValue::Int(0),
                    DbValue::Text("SCAN users".into()),
                ],
                vec![
                    DbValue::Int(1),
                    DbValue::Int(0),
                    DbValue::Text("SEARCH roles USING INDEX roles_pk".into()),
                ],
            ]),
            affected_rows: 0,
        };
        let sqlite = render_plan(&DatabaseKind::Sqlite, &[sqlite]).unwrap();
        assert!(sqlite.contains("SCAN users\n  SEARCH roles USING INDEX roles_pk"));
        assert!(is_expensive_scan("SCAN users"));
        assert!(is_expensive_scan("Clustered Index Scan · users"));
        assert!(!is_expensive_scan("Index Seek · users"));
        let sql_server_plan = render_sqlserver_xml(
            r#"<ShowPlanXML><RelOp PhysicalOp="Clustered Index Scan" LogicalOp="Clustered Index Scan" EstimateRows="12" /></ShowPlanXML>"#,
        )
        .unwrap();
        assert!(
            sql_server_plan
                .contains("Clustered Index Scan · Clustered Index Scan · estimated rows 12")
        );
        assert!(is_expensive_scan(&sql_server_plan));
    }
}
