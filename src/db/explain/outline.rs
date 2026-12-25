//! A common operator tree over the canonical indented output. Unknown lines
//! are kept verbatim, including vendor-specific EXPLAIN ANALYZE output.
use std::collections::BTreeSet;

use crate::{
    i18n::{by_locale, tf, tr},
    studio::html,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Scan,
    Lookup,
    Join,
    Sort,
    Group,
    Filter,
    Limit,
    Other,
}
impl Operation {
    pub fn label(self) -> &'static str {
        match self {
            Self::Scan => tr("扫描"),
            Self::Lookup => tr("索引"),
            Self::Join => by_locale(tr("连接"), "Join"),
            Self::Sort => tr("排序"),
            Self::Group => tr("聚合"),
            Self::Filter => tr("过滤"),
            Self::Limit => tr("限制"),
            Self::Other => tr("算子"),
        }
    }
    fn detect(s: &str) -> Self {
        let name = s.to_ascii_lowercase();
        if super::is_expensive_scan(s) {
            Self::Scan
        } else if name.contains("index")
            || name.starts_with("search ")
            || name.contains("ixscan")
            || name.contains("access ref")
            || name.contains("access eq_ref")
            || name.contains("access range")
        {
            Self::Lookup
        } else if name.contains("join") || name.contains("nested loop") {
            Self::Join
        } else if name.contains("sort") || name.contains("order by") {
            Self::Sort
        } else if name.contains("aggregate") || name.contains("group") || name.contains("distinct")
        {
            Self::Group
        } else if name.contains("filter") {
            Self::Filter
        } else if name.contains("limit") || name.contains("top ") {
            Self::Limit
        } else {
            Self::Other
        }
    }
}
#[derive(Debug)]
pub struct Node {
    pub title: String,
    pub detail: String,
    pub operation: Operation,
    pub depth: usize,
    pub parent: Option<usize>,
    pub last: usize,
    pub cost: Option<f64>,
    pub rows: Option<f64>,
    pub actual: Option<f64>,
    pub duration: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlanDiff {
    pub cost_delta: f64,
    pub scan_delta: isize,
    pub node_delta: isize,
}

#[derive(Debug)]
pub struct Plan {
    pub text: String,
    pub nodes: Vec<Node>,
    pub peak: f64,
    pub scans: usize,
}

fn numeric(s: &str) -> Option<f64> {
    s.trim_start()
        .split(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '+' | '-' | 'E' | 'e')))
        .next()?
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.)
}
fn tagged(line: &str, labels: &[&str]) -> Option<f64> {
    line.split(" · ")
        .skip(1)
        .find_map(|value| labels.iter().find_map(|k| numeric(value.strip_prefix(k)?)))
}

impl Node {
    /// The detail without the figures that a table of the plan has columns for.
    pub fn caption(&self) -> String {
        let has_column = |part: &str| {
            [
                "cost ",
                "read cost ",
                "rows ",
                "estimated rows ",
                "actual ",
                "actual rows ",
            ]
            .iter()
            .any(|tag| part.starts_with(tag))
        };
        let parts: Vec<_> = self
            .detail
            .split(" · ")
            .enumerate()
            .filter(|(index, part)| *index == 0 || !has_column(part))
            .map(|(_, part)| part)
            .collect();
        parts.join(" · ")
    }
}

impl Plan {
    pub fn parse(text: String) -> Self {
        let mut stack = Vec::<(usize, usize)>::new();
        let mut nodes: Vec<Node> = vec![];
        let mut peak: f64 = 0.;
        let mut scans = 0;
        for raw in text.lines().filter(|s| !s.trim().is_empty()) {
            let line = raw.trim();
            let indent = raw.len() - raw.trim_start().len();
            let detail = line.strip_prefix("-> ").unwrap_or(line);
            let i = nodes.len();
            while let Some((_, id)) = stack.pop_if(|(d, _)| *d >= indent) {
                if let Some(node) = nodes.get_mut(id) {
                    node.last = i.saturating_sub(1);
                }
            }
            let parent = stack.last().map(|&(_, id)| id);
            let title = detail
                .split(" · ")
                .next()
                .unwrap_or(detail)
                .split("  (cost=")
                .next()
                .unwrap_or(detail);
            let cost = tagged(detail, &["cost ", "read cost "])
                .or_else(|| numeric(detail.split_once("(cost=")?.1));
            let rows = tagged(
                detail,
                &["rows ", "estimated rows ", "rows/scan ", "docsExamined "],
            )
            .or_else(|| numeric(detail.split_once("rows=")?.1));
            let duration = tagged(
                detail,
                &["actual ", "executionTimeMillisEstimate ", "time ms "],
            )
            .or_else(|| {
                let part = detail.split_once("actual time=")?.1;
                numeric(part.split_once("..")?.1)
            });
            let actual = tagged(detail, &["actual rows ", "nReturned ", "returned "])
                .or_else(|| numeric(detail.split_once("actual time=")?.1.split_once("rows=")?.1));
            let operation =
                Operation::detect(detail.split_once(" · filter ").map_or(detail, |(s, _)| s));
            if operation == Operation::Scan {
                scans += 1
            }
            peak = peak.max(cost.unwrap_or_default());
            nodes.push(Node {
                title: title.to_owned(),
                detail: detail.to_owned(),
                operation,
                depth: stack.len(),
                parent,
                last: i,
                cost,
                rows,
                actual,
                duration,
            });
            stack.push((indent, i))
        }
        for (_, i) in stack {
            nodes[i].last = nodes.len().saturating_sub(1);
        }
        Self {
            text,
            nodes,
            peak,
            scans,
        }
    }
    pub fn visible(&self, collapsed: &BTreeSet<usize>, scans_only: bool) -> Vec<usize> {
        let mut out = Vec::new();
        let mut i = 0;
        while let Some(n) = self.nodes.get(i) {
            if !scans_only || n.operation == Operation::Scan {
                out.push(i)
            }
            i = if !scans_only && collapsed.contains(&i) {
                n.last + 1
            } else {
                i + 1
            };
        }
        out
    }
    pub fn diff(&self, baseline: &Plan) -> PlanDiff {
        PlanDiff {
            cost_delta: self.peak - baseline.peak,
            scan_delta: self.scans as isize - baseline.scans as isize,
            node_delta: self.nodes.len() as isize - baseline.nodes.len() as isize,
        }
    }

    pub fn html(&self) -> String {
        let mut out = String::from(tr(
            r#"<!doctype html><html lang="zh"><meta charset="utf-8"><title>Tabula · 执行计划</title>
<style>body{background:#fcfdfd;color:#1f2936;margin:28px;font:14px/1.6 system-ui}small{color:#657585}
section{padding:10px 12px;border-bottom:1px solid #e5ebef;border-left:2px solid #c3e6df;overflow-wrap:anywhere}
b{color:#007769;margin-right:12px}.scan{background:#fff7ec}.scan b{color:#99510e}code{white-space:pre-wrap}</style>"#,
        ));
        out.push_str(&tf!(
            "<h2>执行计划</h2><p>{} 个算子 · {} 处扫描</p>",
            "<h2>Explain plan</h2><p>{} operators · {} scans</p>",
            self.nodes.len(),
            self.scans
        ));
        for (i, node) in self.nodes.iter().enumerate() {
            let class = if node.operation == Operation::Scan {
                "scan"
            } else {
                "step"
            };
            out.push_str(&format!(
                "<section style=\"margin-left:{}px\" class=\"{class}\"><small>#{}</small> \
                 <b>{}</b><code>{}</code></section>",
                node.depth.min(18) * 24,
                i + 1,
                node.operation.label(),
                html(&node.detail)
            ));
        }
        out.push_str("</html>");
        out
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{
        config::connection::DatabaseKind,
        db::{Column, QueryResultSet, explain::render_plan, value::DbValue},
    };

    #[test]
    fn collapse_keeps_other_branches_and_scan_filter_ignores_folding() {
        let plan = Plan::parse(
            "Hash Join · cost 32.02 · rows 12 · actual 1.24 ms · actual rows 82\n  Hash\n    Seq \
             Scan on <events> · cost 9.2\n  Index Scan on users · cost 1.1\nSCAN orders USING \
             COVERING INDEX latest"
                .into(),
        );
        assert_eq!(plan.scans, 1);
        assert_eq!(plan.nodes[2].parent, Some(1));
        assert_eq!(plan.nodes[4].depth, 0);
        assert_eq!(plan.nodes[0].last, 3);
        assert_eq!(plan.nodes[0].actual, Some(82.));
        assert_eq!(plan.nodes[0].duration, Some(1.24));
        let fold = [1].into_iter().collect();
        assert_eq!(plan.visible(&fold, false), vec![0, 1, 3, 4]);
        assert_eq!(plan.visible(&fold, true), vec![2]);
        assert_eq!(plan.peak, 32.02);
        assert!(plan.html().contains("&lt;events&gt;"));
    }
    #[test]
    fn test_should_caption_a_step_without_the_figures_of_the_table() {
        let line = "Seq Scan on orders · cost 328.00 · rows 9 · actual 1.2 ms · filter (total > 1)";
        let plan = Plan::parse(line.into());
        assert_eq!(
            plan.nodes[0].caption(),
            "Seq Scan on orders · filter (total > 1)"
        );
    }

    #[test]
    fn mysql_ordering_and_cost_paths_survive_normalization() {
        let value = serde_json::json!({"query_block":{"cost_info":{"query_cost":"2.50"},"ordering_operation":{"using_filesort":true,"table":{"table_name":"events","access_type":"ALL","rows_examined_per_scan":9,"cost_info":{"read_cost":"1.3"}}}}});
        let result = QueryResultSet {
            columns: vec![Column {
                name: "EXPLAIN".into(),
            }],
            rows: Arc::new(vec![vec![DbValue::Json(value.to_string())]]),
            affected_rows: 0,
        };
        let plan = Plan::parse(render_plan(&DatabaseKind::Mysql, &[result]).unwrap());
        assert_eq!(plan.nodes[0].cost, Some(2.5));
        assert_eq!(plan.nodes[1].operation, Operation::Sort);
        assert_eq!(plan.nodes[2].cost, Some(1.3));
        assert_eq!(plan.nodes[2].rows, Some(9.));
        assert_eq!(plan.nodes[2].depth, 2);
        assert_eq!(plan.scans, 1);
    }

    #[test]
    fn test_should_compute_plan_diff_against_baseline() {
        let base = Plan::parse("Seq Scan on orders · cost 100.0\nSort · cost 120.0".into());
        let improved = Plan::parse("Index Scan on orders · cost 12.5".into());
        let delta = improved.diff(&base);
        assert!((delta.cost_delta - (-107.5)).abs() < 1e-6);
        assert_eq!(delta.scan_delta, -1);
        assert_eq!(delta.node_delta, -1);
    }
}
