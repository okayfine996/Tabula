//! Requests to AI services.
//!
//! Every request goes through [`stream()`], which only accepts an [`Outbound`]: text that has
//! passed the credential check. This module knows nothing about databases or the interface.
mod endpoint;
pub mod external;
pub mod journal;
mod models;
mod outbound;
mod parameters;
pub mod picture;
mod sse;
mod stream;
#[cfg(test)]
pub mod testing;
mod tools;
mod wire;

pub(crate) use parameters::{
    Effort, Generation as GenerationMode, ModelParameters, OutputLimit, Temperature,
};

pub use self::{
    endpoint::{Endpoint, ModelName},
    models::list,
    outbound::{
        Item, Message, Outbound, OutboundError, Part, PartSource, Role, Say, contains_credential,
    },
    picture::Picture,
    stream::{Busy, EVENT_BUFFER, Event, Finish, Reply, Service, complete, converse, stream},
    tools::{Call, Original, PLUGIN_PREFIX, Tool},
};

/// Languages whose fenced code can be offered for SQL review.
pub fn is_sql_language(language: &str) -> bool {
    matches!(
        language.trim().to_ascii_lowercase().as_str(),
        "sql" | "mysql" | "pgsql" | "postgresql" | "sqlite" | "tsql" | "plsql"
    )
}

/// Only explicit SQL fences become editor actions. A prose mention of a
/// fence or an incomplete block never becomes executable text.
pub fn sql_suggestions(response: &str) -> Vec<String> {
    let mut lines = response.lines();
    let mut out = Vec::new();
    while let Some(line) = lines.next() {
        let line = line.trim();
        let Some(delim) = ["```", "~~~"].into_iter().find(|d| line.starts_with(d)) else {
            continue;
        };
        let sql = line.strip_prefix(delim).is_some_and(is_sql_language);
        let mut code = String::new();
        for line in lines.by_ref() {
            if line.trim() == delim {
                if sql && !code.trim().is_empty() {
                    out.push(code.trim().to_owned());
                }
                break;
            }
            if sql {
                code.push_str(line);
                code.push('\n');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_actions_ignore_other_languages_and_incomplete_excerpts() {
        let input = "```py\nsome_text\n```\n```SQL\nSELECT 1\n```\n~~~PostgreSQL\nSELECT \
                     2;\n~~~\n```sql\nSELECT 3";
        assert_eq!(sql_suggestions(input), ["SELECT 1", "SELECT 2;"]);
    }
}
