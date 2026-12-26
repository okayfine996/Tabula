//! Redis commands, one per line.
use anyhow::{Result, bail};

use crate::{
    db::PageQueryRequest,
    engine::{
        CommandLanguage, ReadCommands, Statement,
        redis::{
            driver::{contains_credentials, is_unsafe_command, is_write_command, parse_commands},
            reading::Reading,
        },
    },
    i18n::tr,
};

pub(super) struct Commands;

impl CommandLanguage for Commands {
    fn reading(&self) -> Option<&'static dyn ReadCommands> {
        Some(&Reading)
    }

    fn row_filter(&self) -> Option<&'static str> {
        None
    }

    fn browse(&self, request: &PageQueryRequest) -> String {
        format!(
            "TYPE \"{}\"",
            request.table.replace('\\', "\\\\").replace('"', "\\\"")
        )
    }

    fn count(&self, _table: &str, _filter: Option<&str>) -> Option<String> {
        None
    }

    fn parse(&self, script: &str) -> Result<Vec<Statement>> {
        Ok(parse_commands(script)?
            .iter()
            .map(|parts| {
                let writes = is_write_command(parts);
                Statement {
                    text: parts.join(" "),
                    writes,
                    needs_confirmation: is_unsafe_command(parts),
                    changes_catalog: writes,
                    reads_data: !writes,
                }
            })
            .collect())
    }

    fn at_cursor(&self, script: &str, cursor: usize) -> Option<String> {
        let start = script.get(..cursor)?.rfind('\n').map_or(0, |i| i + 1);
        let line = script[start..].lines().next()?.trim();
        (!line.is_empty() && !line.starts_with('#')).then(|| line.to_owned())
    }

    fn format(&self, _script: &str) -> Result<(String, &'static str)> {
        bail!(tr("Redis 命令按行执行，参数空格与引号保持原样"))
    }

    fn has_credentials(&self, script: &str) -> bool {
        contains_credentials(script)
    }
}
