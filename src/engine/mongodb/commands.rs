//! MongoDB database commands, as documents or in the syntax of the shell.
use anyhow::{Result, anyhow};
use mongodb::bson::Bson;
use serde_json::{Value, json};

use crate::{
    db::PageQueryRequest,
    engine::{
        CommandLanguage, ReadCommands, Statement,
        mongodb::{
            driver::{
                at_cursor, filter_document, format_commands, is_unsafe_command, is_write_command,
                parse_commands,
            },
            reading::Reading,
        },
    },
    i18n::{tf, tr},
};

pub(super) struct Commands;

/// The filter as a document. A filter that the server never receives stays as the user wrote it.
fn filter_value(filter: Option<&str>) -> Value {
    filter_document(filter).map_or_else(
        |_| filter.into(),
        |document| Bson::Document(document).into_relaxed_extjson(),
    )
}

impl CommandLanguage for Commands {
    fn reading(&self) -> Option<&'static dyn ReadCommands> {
        Some(&Reading)
    }

    fn row_filter(&self) -> Option<&'static str> {
        Some("JSON")
    }

    fn browse(&self, request: &PageQueryRequest) -> String {
        let mut command = json!({
            "find": request.table,
            "filter": filter_value(request.where_clause.as_deref()),
        });
        if !request.order_by.is_empty() {
            command["sort"] = request
                .order_by
                .iter()
                .map(|(field, descending)| (field.clone(), json!(if *descending { -1 } else { 1 })))
                .collect();
        }
        if request.offset > 0 {
            command["skip"] = request.offset.into();
        }
        command["limit"] = request.limit.into();
        command.to_string()
    }

    fn count(&self, table: &str, filter: Option<&str>) -> Option<String> {
        Some(json!({"count": table, "query": filter_value(filter)}).to_string())
    }

    fn parse(&self, script: &str) -> Result<Vec<Statement>> {
        Ok(parse_commands(script)?
            .iter()
            .map(|command| {
                let writes = is_write_command(command);
                let name = command.keys().next().map(String::as_str);
                Statement {
                    text: serde_json::to_string(command).unwrap_or_default(),
                    writes,
                    needs_confirmation: is_unsafe_command(command),
                    changes_catalog: writes,
                    reads_data: !writes
                        && matches!(
                            name,
                            Some("find" | "aggregate" | "count" | "distinct" | "mapReduce")
                        ),
                }
            })
            .collect())
    }

    fn at_cursor(&self, script: &str, cursor: usize) -> Option<String> {
        at_cursor(script, cursor)
    }

    fn format(&self, script: &str) -> Result<(String, &'static str)> {
        format_commands(script)
            .map(|text| (text, tr("已格式化为 MongoDB 扩展 JSON")))
            .map_err(|error| {
                anyhow!(tf!(
                    "MongoDB 命令无效 · {error:#}",
                    "Invalid MongoDB command · {error:#}"
                ))
            })
    }
}

#[cfg(test)]
mod tests {
    use anyhow::{Context, Result};

    use super::*;

    #[test]
    fn test_should_write_the_command_that_loads_a_page() -> Result<()> {
        let mut request = PageQueryRequest {
            table: "city".into(),
            schema: None,
            limit: 201,
            offset: 400,
            order_by: vec![("age".into(), true), ("_id".into(), false)],
            where_clause: Some(r#"{"name":"杭州"}"#.into()),
        };
        let command = Commands.browse(&request);
        assert_eq!(
            command,
            r#"{"find":"city","filter":{"name":"杭州"},"sort":{"age":-1,"_id":1},"skip":400,"limit":201}"#
        );
        assert_eq!(Commands.parse(&command)?.len(), 1);
        request.offset = 0;
        request.order_by.clear();
        request.where_clause = Some("{broken".into());
        assert_eq!(
            Commands.browse(&request),
            r#"{"find":"city","filter":"{broken","limit":201}"#
        );
        let count = Commands.count("city", None).context("count")?;
        assert_eq!(count, r#"{"count":"city","query":{}}"#);
        assert!(!Commands.parse(&count)?[0].writes);
        Ok(())
    }
}
