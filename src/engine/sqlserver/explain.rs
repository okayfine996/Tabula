//! XML showplans.
use anyhow::Result;
use regex::Regex;

use crate::{
    db::{QueryResultSet, value::DbValue},
    engine::explain::Explain,
};

pub(super) struct Plan;

impl Explain for Plan {
    fn plans_writes(&self) -> bool {
        true
    }

    fn needs_driver(&self) -> bool {
        true
    }

    fn command(&self, statement: &str, analyze: bool) -> Result<String> {
        let option = if analyze {
            "STATISTICS XML"
        } else {
            "SHOWPLAN_XML"
        };
        Ok(format!("SET {option} ON; {statement}; SET {option} OFF"))
    }

    fn render(&self, results: &[QueryResultSet]) -> Option<String> {
        let values = results
            .iter()
            .flat_map(|result| result.rows.iter())
            .flat_map(|row| row.iter());
        for value in values {
            if let DbValue::Text(xml) | DbValue::Json(xml) = value
                && (xml.contains("<ShowPlanXML") || xml.contains("<StmtSimple"))
            {
                return render_xml(xml);
            }
        }
        None
    }
}

fn render_xml(xml: &str) -> Option<String> {
    let tags = Regex::new(r"(?s)</?RelOp\b[^>]*>").ok()?;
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

#[cfg(test)]
mod tests {
    use super::render_xml;
    use crate::db::explain::is_expensive_scan;

    #[test]
    fn test_should_draw_xml_plan_with_estimates() {
        let sql_server_plan = render_xml(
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
