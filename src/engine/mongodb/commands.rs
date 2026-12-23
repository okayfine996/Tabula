//! MongoDB database commands, as documents or in the syntax of the shell.
use anyhow::{Result, anyhow};

use crate::{
    engine::{
        CommandLanguage, Statement,
        mongodb::driver::{
            at_cursor, format_commands, is_unsafe_command, is_write_command, parse_commands,
        },
    },
    i18n::{tf, tr},
};

pub(super) struct Commands;

impl CommandLanguage for Commands {
    fn browse(&self, table: &str, limit: u32) -> String {
        serde_json::json!({"find": table, "filter": {}, "limit": limit}).to_string()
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
