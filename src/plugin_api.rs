use std::sync::Arc;

use gpui_shell::{HostError, HostModule, HostValue};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};

use crate::{
    db::{Column, value::DbValue},
    studio::agent::plugin::Desk,
};

/// JavaScript has no larger exact whole numbers.
const MAX_WHOLE: f64 = 9_007_199_254_740_991.0;

#[derive(Clone, Debug)]
pub struct CellFormatter {
    /// The id of the plugin, whose formatters go when it closes.
    pub owner: String,
    pub name: String,
    pub column: Option<String>,
    pub style: String,
    pub prefix: String,
    pub suffix: String,
    pub replacement: String,
}

pub type SharedCellFormatters = Arc<Mutex<Vec<CellFormatter>>>;
pub type SharedRows = Arc<Mutex<Vec<Value>>>;

/// The host API granted to local plugins. It exposes current-result data and
/// pure data helpers; plugins receive no implicit credential, clipboard,
/// filesystem, or network access.
pub fn host_module(formatters: SharedCellFormatters, rows: SharedRows, desk: Desk) -> HostModule {
    let owner = desk.plugin().to_owned();
    with_agent_tools(HostModule::new("tabula"), desk)
        .declarations(
            "export function formatCell(value: unknown, style?: string): string;\nexport function \
             generateMockRows(schema: Array<{name: string, type: string}>, count?: number): \
             object[];\nexport function maskRows(rows: object[], columns: string[], replacement?: \
             string): object[];\nexport function currentRows(): object[];\nexport function \
             registerCellFormatter(formatter: {name: string, column?: string, style?: string, \
             prefix?: string, suffix?: string, replacement?: string}): boolean;\nexport interface \
             AgentTool {name: string, description: string, parameters: object}\nexport interface \
             AgentCall {id: number, tool: string, arguments: any}\nexport function \
             registerAgentTools(tools: AgentTool[]): boolean;\nexport function nextAgentCall(): \
             Promise<AgentCall>;\nexport function finishAgentCall(id: number, result: unknown, \
             failed?: boolean): boolean;",
        )
        .function("formatCell", |arguments| {
            let value = host_to_json(arguments.value(0)?);
            let style = arguments
                .get(1)
                .and_then(HostValue::as_str)
                .unwrap_or("plain");
            Ok(HostValue::from(format_cell(&value, style)))
        })
        .function("generateMockRows", |arguments| {
            let schema = host_to_json(arguments.value(0)?);
            let schema = schema
                .as_array()
                .ok_or_else(|| HostError::new("schema must be an array"))?;
            let count = arguments
                .get(1)
                .and_then(HostValue::as_number)
                .unwrap_or(10.0)
                .clamp(0.0, 1_000.0) as usize;
            let rows = (0..count)
                .map(|row_index| {
                    let mut row = Map::new();
                    for column in schema {
                        let Some(name) = column.get("name").and_then(Value::as_str) else {
                            continue;
                        };
                        let kind = column
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or("text")
                            .to_ascii_lowercase();
                        let value = mock_value(&kind, row_index);
                        row.insert(name.to_owned(), value);
                    }
                    Value::Object(row)
                })
                .collect::<Vec<_>>();
            Ok(json_to_host(Value::Array(rows)))
        })
        .function("maskRows", |arguments| {
            let rows = host_to_json(arguments.value(0)?);
            let columns = host_to_json(arguments.value(1)?);
            let columns = columns
                .as_array()
                .ok_or_else(|| HostError::new("columns must be an array"))?
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>();
            let replacement = arguments
                .get(2)
                .and_then(HostValue::as_str)
                .unwrap_or("••••••");
            let Some(rows) = rows.as_array() else {
                return Err(HostError::new("rows must be an array"));
            };
            let masked = rows
                .iter()
                .map(|row| {
                    let mut row = row.clone();
                    if let Some(object) = row.as_object_mut() {
                        for column in &columns {
                            if object.contains_key(*column) {
                                object.insert(
                                    (*column).to_owned(),
                                    Value::String(replacement.into()),
                                );
                            }
                        }
                    }
                    row
                })
                .collect::<Vec<_>>();
            Ok(json_to_host(Value::Array(masked)))
        })
        .function("currentRows", move |_| {
            Ok(json_to_host(Value::Array(rows.lock().clone())))
        })
        .function("registerCellFormatter", move |arguments| {
            let spec = host_to_json(arguments.value(0)?);
            let Some(object) = spec.as_object() else {
                return Err(HostError::new("formatter must be an object"));
            };
            let Some(name) = object.get("name").and_then(Value::as_str) else {
                return Err(HostError::new("formatter name is required"));
            };
            if name.trim().is_empty() || name.chars().count() > 64 {
                return Err(HostError::new(
                    "formatter name must contain 1 to 64 characters",
                ));
            }
            let style = object
                .get("style")
                .and_then(Value::as_str)
                .unwrap_or("plain");
            if !matches!(
                style,
                "plain" | "json" | "upper" | "lower" | "bytes" | "timestamp" | "mask"
            ) {
                return Err(HostError::new("unsupported cell formatter style"));
            }
            let formatter = CellFormatter {
                owner: owner.clone(),
                name: name.to_owned(),
                column: object
                    .get("column")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                style: style.to_owned(),
                prefix: object
                    .get("prefix")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .chars()
                    .take(128)
                    .collect(),
                suffix: object
                    .get("suffix")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .chars()
                    .take(128)
                    .collect(),
                replacement: object
                    .get("replacement")
                    .and_then(Value::as_str)
                    .unwrap_or("••••••")
                    .chars()
                    .take(128)
                    .collect(),
            };
            let mut registered = formatters.lock();
            if registered
                .iter()
                .any(|existing| existing.name == formatter.name)
            {
                return Err(HostError::new(
                    "formatter names must be unique across enabled plugins",
                ));
            }
            if registered.len() < 128 {
                registered.push(formatter);
            } else {
                return Err(HostError::new("formatter limit reached"));
            }
            Ok(HostValue::Bool(true))
        })
}

/// Lets a plugin offer tools to the agent. It fetches its calls, because a script cannot be called
/// from outside.
fn with_agent_tools(module: HostModule, desk: Desk) -> HostModule {
    let (next, finish) = (desk.clone(), desk.clone());
    let refused = |error: anyhow::Error| HostError::new(format!("{error:#}"));
    module
        .function("registerAgentTools", move |arguments| {
            let tools = host_to_json(arguments.value(0)?);
            desk.register(tools).map_err(refused)?;
            Ok(HostValue::Bool(true))
        })
        .async_function("nextAgentCall", move |_| {
            let desk = next.clone();
            Ok(async move {
                let order = desk.next().await.map_err(refused)?;
                Ok(json_to_host(json!({
                    "id": order.id, "tool": order.tool, "arguments": order.arguments,
                })))
            })
        })
        .function("finishAgentCall", move |arguments| {
            let id = u64::try_from(arguments.integer(0)?);
            let id = id.map_err(|_| HostError::new("the id is not one of a call"))?;
            let text = match arguments.get(1) {
                Some(HostValue::Str(text)) => text.clone(),
                Some(value) => host_to_json(value).to_string(),
                None => return Err(HostError::new("a result is required")),
            };
            let has_failed = arguments.get(2).and_then(HostValue::as_bool);
            let result = if has_failed.unwrap_or_default() {
                Err(text)
            } else {
                Ok(text)
            };
            Ok(HostValue::Bool(finish.finish(id, result)))
        })
}

pub fn format_grid_cell_with_formatter(value: &DbValue, formatter: &CellFormatter) -> String {
    let json = db_value_json(value);
    let mut output = format_cell(&json, &formatter.style);
    if formatter.style == "mask" && !matches!(value, DbValue::Null) {
        output = formatter.replacement.clone();
    }
    format!("{}{output}{}", formatter.prefix, formatter.suffix)
}

pub fn result_rows(columns: &[Column], rows: &[Vec<DbValue>]) -> Vec<Value> {
    rows.iter()
        .map(|row| {
            Value::Object(
                columns
                    .iter()
                    .zip(row)
                    .map(|(column, value)| (column.name.clone(), db_value_json(value)))
                    .collect(),
            )
        })
        .collect()
}

fn db_value_json(value: &DbValue) -> Value {
    match value {
        DbValue::Null => Value::Null,
        DbValue::Bool(value) => Value::Bool(*value),
        DbValue::Int(value) => Value::from(*value),
        DbValue::Float(value) => serde_json::Number::from_f64(*value)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        DbValue::Text(value) | DbValue::DateTime(value) => Value::String(value.clone()),
        DbValue::Json(value) => {
            serde_json::from_str(value).unwrap_or_else(|_| Value::String(value.clone()))
        }
        DbValue::Bytes(value) => Value::String(base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            value,
        )),
    }
}

fn format_cell(value: &Value, style: &str) -> String {
    match style {
        "json" => serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string()),
        "upper" => value.as_str().unwrap_or(&value.to_string()).to_uppercase(),
        "lower" => value.as_str().unwrap_or(&value.to_string()).to_lowercase(),
        "bytes" => value
            .as_u64()
            .map(human_bytes)
            .unwrap_or_else(|| value.to_string()),
        "timestamp" => value
            .as_i64()
            .and_then(chrono::DateTime::from_timestamp_millis)
            .map(|time| time.to_rfc3339())
            .unwrap_or_else(|| value.to_string()),
        _ => value
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| value.to_string()),
    }
}

pub(crate) fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn mock_value(kind: &str, row_index: usize) -> Value {
    let index = row_index + 1;
    if kind.contains("bool") {
        Value::Bool(index.is_multiple_of(2))
    } else if kind.contains("int") || kind.contains("serial") {
        Value::from(index as u64)
    } else if kind.contains("float") || kind.contains("double") || kind.contains("decimal") {
        Value::from(index as f64 + 0.25)
    } else if kind.contains("date") || kind.contains("time") {
        Value::String(format!("2025-01-{:02}T12:00:00Z", (index % 28) + 1))
    } else if kind.contains("json") || kind.contains("object") {
        serde_json::json!({"sample": index})
    } else {
        Value::String(format!("sample-{index}"))
    }
}

fn host_to_json(value: &HostValue) -> Value {
    match value {
        HostValue::Null => Value::Null,
        HostValue::Bool(value) => Value::Bool(*value),
        // JavaScript has one kind of number. A whole one must not come back as 8.0.
        HostValue::Number(value) if value.fract() == 0.0 && value.abs() <= MAX_WHOLE => {
            Value::from(*value as i64)
        }
        HostValue::Number(value) => serde_json::Number::from_f64(*value)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        HostValue::Str(value) => Value::String(value.clone()),
        HostValue::Array(values) => Value::Array(values.iter().map(host_to_json).collect()),
        HostValue::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), host_to_json(value)))
                .collect(),
        ),
    }
}

fn json_to_host(value: Value) -> HostValue {
    match value {
        Value::Null => HostValue::Null,
        Value::Bool(value) => HostValue::Bool(value),
        Value::Number(value) => HostValue::Number(value.as_f64().unwrap_or_default()),
        Value::String(value) => HostValue::Str(value),
        Value::Array(values) => HostValue::Array(values.into_iter().map(json_to_host).collect()),
        Value::Object(fields) => HostValue::Object(
            fields
                .into_iter()
                .map(|(key, value)| (key, json_to_host(value)))
                .collect(),
        ),
    }
}
