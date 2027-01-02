//! Tools that reach the user and no database: a draft of SQL to review, and a question.
//!
//! Neither changes anything. A draft waits in the conversation until the user opens it beside the
//! text of the editor, and an answer to a question never allows an operation.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::{
    change::turns_text,
    tools::{MAX_SQL, shorten},
};
use crate::{
    ai::{Call, Tool},
    config::connection::DatabaseKind,
    i18n::{by_locale, tr},
};

pub(super) const DRAFT: &str = "propose_sql";
pub(super) const ASK: &str = "ask_user";

/// The longest description of a draft, in characters. It has to fit in one line.
const MAX_SUMMARY: usize = 120;
/// The longest question, in characters.
const MAX_QUESTION: usize = 600;
const MAX_OPTIONS: usize = 6;
/// The longest option, in characters.
const MAX_OPTION: usize = 200;
/// The longest answer of the user that is sent, in characters.
pub const MAX_ANSWER: usize = 2_000;

/// SQL for the editor of the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Draft {
    pub(super) sql: String,
    pub(super) summary: String,
}

/// A question of the model. The user can always answer with their own words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inquiry {
    pub question: String,
    pub options: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Drafting {
    sql: String,
    summary: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asking {
    question: String,
    #[serde(default)]
    options: Vec<String>,
}

/// The tools for this engine. Only SQL has an editor in which a draft can be reviewed.
pub(super) fn tools(kind: &DatabaseKind) -> Vec<Tool> {
    let draft = Tool {
        name: DRAFT.into(),
        description: by_locale(
            "把写好或改好的 SQL \
             作为草稿交给用户审阅。不会执行，也不会直接改动编辑器。用户要求编写、改写、\
             修复或优化查询时使用。sql 是完整的语句，不要省略未改动的部分。summary \
             用一句话说明写了什么或改了什么。",
            "Hand over SQL that you have written or changed as a draft to review. It does not run \
             and does not change the editor by itself. Use it when the user wants a query \
             written, rewritten, fixed or optimized. sql is the whole statement, including the \
             parts that stay the same. summary says in one sentence what it does or what has \
             changed.",
        )
        .into(),
        arguments: schema(
            &json!({"sql": {"type": "string"}, "summary": {"type": "string"}}),
            &json!(["sql", "summary"]),
        ),
    };
    let ask = Tool {
        name: ASK.into(),
        description: by_locale(
            "向用户提一个问题，并等待回答。只在答案会影响结果、并且无法从数据库查到时使用，\
             例如指标的口径。options 是最多 6 \
             个简短的选项，用户也可以自己填写。不要用它请求执行权限，回答也不代表允许写入。",
            "Ask the user one question and wait for the answer. Use it only when the answer \
             changes the result and the database cannot tell, such as how a metric is defined. \
             options holds up to 6 short choices. The user can also type an answer. Do not ask \
             for permission with it: an answer does not allow a write.",
        )
        .into(),
        arguments: schema(
            &json!({
                "question": {"type": "string"},
                "options": {"type": "array", "items": {"type": "string"}},
            }),
            &json!(["question"]),
        ),
    };
    kind.is_sql()
        .then_some(draft)
        .into_iter()
        .chain([ask])
        .collect()
}

fn schema(properties: &Value, required: &Value) -> Value {
    json!({
        "type": "object", "properties": properties, "required": required,
        "additionalProperties": false,
    })
}

fn arguments<T: DeserializeOwned>(call: &Call) -> Result<T> {
    let arguments = call.object().context(tr("参数不是有效的 JSON 对象"))?;
    serde_json::from_value(Value::Object(arguments)).context(tr("参数不是有效的 JSON 对象"))
}

/// One line that reads in the order it is written.
fn line(text: &str, limit: usize) -> String {
    let text = text.replace(|c: char| c.is_control() || turns_text(c), " ");
    let text = text.trim();
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", text.get(..end).unwrap_or_default()),
        None => text.to_owned(),
    }
}

impl Draft {
    /// Reads a call. The error is a result for the model.
    pub(super) fn read(call: &Call) -> Result<Self> {
        let Drafting { sql, summary } = arguments(call)?;
        ensure!(sql.len() <= MAX_SQL, tr("SQL 过长"));
        ensure!(
            !sql.trim().is_empty(),
            by_locale("SQL 为空", "The SQL is empty")
        );
        ensure!(
            !sql.contains(|c: char| turns_text(c) || c == '\0'),
            by_locale(
                "SQL 含有会改变显示顺序的字符",
                "The SQL has characters that change the order in which it reads"
            )
        );
        let summary = line(&summary, MAX_SUMMARY);
        ensure!(
            !summary.is_empty(),
            by_locale("summary 为空", "The summary is empty")
        );
        Ok(Self {
            sql: sql.trim().to_owned(),
            summary,
        })
    }
}

impl Inquiry {
    /// Reads a call. The error is a result for the model.
    pub(super) fn read(call: &Call) -> Result<Self> {
        let Asking { question, options } = arguments(call)?;
        let question = line(&question, MAX_QUESTION);
        ensure!(
            !question.is_empty(),
            by_locale("问题为空", "The question is empty")
        );
        ensure!(
            options.len() <= MAX_OPTIONS,
            by_locale("最多 6 个选项", "There can be up to 6 options")
        );
        let mut known = Vec::with_capacity(options.len());
        for option in options {
            let option = line(&option, MAX_OPTION);
            if !option.is_empty() && !known.contains(&option) {
                known.push(option);
            }
        }
        Ok(Self {
            question,
            options: known,
        })
    }
}

/// What the user has answered, as it is sent. `None` for an empty answer.
pub(super) fn answered(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| shorten(text, MAX_ANSWER))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, arguments: &Value) -> Call {
        Call {
            id: "1".into(),
            name: name.into(),
            arguments: arguments.to_string(),
        }
    }

    #[test]
    fn test_should_offer_drafts_only_where_there_is_sql() {
        let names = |kind| {
            let tools = tools(&kind).into_iter();
            tools.map(|tool| tool.name).collect::<Vec<_>>()
        };
        assert_eq!(names(DatabaseKind::Postgres), [DRAFT, ASK]);
        assert_eq!(names(DatabaseKind::Redis), [ASK]);
    }

    #[test]
    fn test_should_refuse_a_draft_that_cannot_be_reviewed() -> Result<()> {
        let read = |sql: &str, summary: &str| {
            Draft::read(&call(DRAFT, &json!({"sql": sql, "summary": summary})))
        };
        assert!(read(" ", "x").is_err());
        assert!(read("SELECT 1", "\n").is_err());
        assert!(read("SELECT '\u{202e}x'", "x").is_err());
        assert!(read(&"x".repeat(MAX_SQL + 1), "x").is_err());
        let draft = read("\nSELECT 1;\n", "one\nline")?;
        assert_eq!(draft.sql, "SELECT 1;");
        assert_eq!(draft.summary, "one line");
        Ok(())
    }

    #[test]
    fn test_should_bound_the_options_of_a_question() -> Result<()> {
        let read = |options: Value| {
            Inquiry::read(&call(ASK, &json!({"question": "?", "options": options})))
        };
        assert_eq!(read(json!(["a", " a ", "", "b"]))?.options, ["a", "b"]);
        assert!(read(json!(["1", "2", "3", "4", "5", "6", "7"])).is_err());
        assert!(Inquiry::read(&call(ASK, &json!({"question": " "}))).is_err());
        assert!(
            Inquiry::read(&call(ASK, &json!({"question": "?"})))?
                .options
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn test_should_bound_an_answer_and_ignore_an_empty_one() {
        assert_eq!(answered(" \n"), None);
        assert_eq!(answered(" paid orders "), Some("paid orders".to_owned()));
        let long = answered(&"x".repeat(MAX_ANSWER * 2)).map(|text| text.chars().count());
        assert!(
            long.is_some_and(|length| length < MAX_ANSWER + 200),
            "{long:?}"
        );
    }
}
