//! Tools of plugins.
//!
//! ```text
//!  plugin ──register once──▶ Shelf ──the user turns it on──▶ offered to the model
//!    │  ▲                                                        │ call
//!    │  └──next call── Desk ◀──the user allows this one call─────┘
//!    └─────result─────▶
//! ```
//!
//! A script cannot be called from outside, so a plugin fetches its calls. It only gets the name of
//! the tool and the arguments that the user has read. What it returns is data from outside.
//!
//! The agreement of the user is for the tools and the access that they could read. If a plugin asks
//! for something else, its tools are off again.
use std::{collections::BTreeMap, sync::Arc};

use anyhow::{Context, Result, ensure};
use parking_lot::Mutex;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Number, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};

use super::tools::shorten;
use crate::{
    ai::{Call, Tool},
    db::value::hex_bytes,
    i18n::{tf, tr},
};

/// What the names of these tools begin with, so that none can stand for a tool of ours.
const PREFIX: &str = "plugin_";
const MAX_TOOLS: usize = 8;
/// All tools of plugins together.
const MAX_OFFERED: usize = 16;
const MAX_DESCRIPTION: usize = 500;
const MAX_SCHEMA: usize = 4_000;
const MAX_ARGUMENTS: usize = 8_000;
const MAX_RESULT: usize = 12_000;
/// More digits can change in JavaScript.
const MAX_DIGITS: usize = 15;
/// JavaScript has no larger whole numbers.
const MAX_NUMBER: f64 = 9_007_199_254_740_991.0;

/// What a plugin may reach, as its manifest says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Access {
    /// One line for each kind of access, for the user.
    pub lines: Vec<String>,
    /// Whether it may send something by itself.
    pub can_send: bool,
    /// The part of the manifest itself, which does not depend on the language.
    pub asked: String,
}

/// A tool as the plugin describes it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginTool {
    pub name: String,
    pub description: String,
    /// The JSON schema of the arguments.
    pub parameters: Value,
}

/// A plugin that is open and has tools.
#[derive(Clone, Debug)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub access: Access,
    pub tools: Vec<PluginTool>,
    /// Changes with the tools and with the access.
    pub digest: String,
    calls: mpsc::Sender<Job>,
}

/// One call that the user has allowed.
#[derive(Debug)]
struct Job {
    tool: String,
    arguments: Value,
    answer: oneshot::Sender<Result<String, String>>,
}

/// The plugins with tools. Everything that shows or uses them shares it.
#[derive(Clone, Debug, Default)]
pub struct Shelf(Arc<Mutex<BTreeMap<String, Provider>>>);

impl Shelf {
    pub fn providers(&self) -> Vec<Provider> {
        self.0.lock().values().cloned().collect()
    }

    /// The plugins that the user has turned on, as `chosen` names them with their digests.
    pub fn enabled(&self, chosen: &BTreeMap<String, String>) -> Vec<Provider> {
        let mut found = self.providers();
        found.retain(|one| chosen.get(&one.id) == Some(&one.digest));
        found
    }

    /// The place of a plugin that is about to open. It is not on the shelf before it has tools.
    pub fn desk(&self, id: String, name: String, access: Access) -> Desk {
        let (calls, waiting) = mpsc::channel(1);
        Desk {
            shelf: self.clone(),
            owner: Arc::new((id, name, access)),
            calls,
            waiting: Arc::new(AsyncMutex::new(waiting)),
            open: Arc::default(),
        }
    }

    pub fn remove(&self, id: &str) {
        self.0.lock().remove(id);
    }
}

/// What a plugin uses to offer its tools and to fetch its calls. Each plugin has its own, so it
/// cannot speak for another one.
#[derive(Clone, Debug)]
pub struct Desk {
    shelf: Shelf,
    owner: Arc<(String, String, Access)>,
    calls: mpsc::Sender<Job>,
    waiting: Arc<AsyncMutex<mpsc::Receiver<Job>>>,
    open: Arc<Mutex<Open>>,
}

#[derive(Debug, Default)]
struct Open {
    last: u64,
    answers: BTreeMap<u64, oneshot::Sender<Result<String, String>>>,
}

/// A call as the plugin gets it.
#[derive(Clone, Debug, PartialEq)]
pub struct Order {
    pub id: u64,
    pub tool: String,
    pub arguments: Value,
}

impl Desk {
    /// Offers the tools of the plugin. This works once, so that they cannot change behind the
    /// agreement of the user.
    ///
    /// # Errors
    /// Returns an error if a tool is not acceptable or the plugin already has tools.
    pub fn register(&self, tools: Value) -> Result<()> {
        let tools = serde_json::from_value::<Vec<PluginTool>>(tools)?;
        ensure!(
            (1..=MAX_TOOLS).contains(&tools.len()),
            "a plugin registers 1 to {MAX_TOOLS} tools"
        );
        for (index, tool) in tools.iter().enumerate() {
            check(tool)?;
            let is_new = tools
                .iter()
                .take(index)
                .all(|other| other.name != tool.name);
            ensure!(is_new, "two tools are named {}", tool.name);
        }
        let (id, name, access) = &*self.owner;
        let described = tools
            .iter()
            .map(|tool| json!([tool.name, tool.description, tool.parameters]));
        let whole = json!([access.asked, described.collect::<Vec<_>>()]).to_string();
        let mut shelf = self.shelf.0.lock();
        ensure!(!shelf.contains_key(id), "the tools are already registered");
        shelf.insert(
            id.clone(),
            Provider {
                id: id.clone(),
                name: name.clone(),
                access: access.clone(),
                tools,
                digest: hex_bytes(&Sha256::digest(whole)),
                calls: self.calls.clone(),
            },
        );
        Ok(())
    }

    /// Waits for the next call.
    ///
    /// # Errors
    /// Returns an error if no call can come any more.
    pub async fn next(&self) -> Result<Order> {
        loop {
            let job = self.waiting.lock().await.recv().await;
            let job = job.context("no call can come any more")?;
            // Nobody wants a call that the user has stopped in the meantime.
            if job.answer.is_closed() {
                continue;
            }
            let mut open = self.open.lock();
            open.answers.retain(|_, answer| !answer.is_closed());
            open.last += 1;
            let id = open.last;
            open.answers.insert(id, job.answer);
            return Ok(Order {
                id,
                tool: job.tool,
                arguments: job.arguments,
            });
        }
    }

    /// Gives back a result. Returns whether somebody still waited for it.
    pub fn finish(&self, id: u64, result: Result<String, String>) -> bool {
        let answer = self.open.lock().answers.remove(&id);
        answer.is_some_and(|answer| answer.send(result).is_ok())
    }
}

fn check(tool: &PluginTool) -> Result<()> {
    let name = Regex::new("^[a-z][a-z0-9_]{0,39}$")?;
    ensure!(
        name.is_match(&tool.name),
        "a tool name has 1 to 40 lower-case letters, digits and _, and begins with a letter"
    );
    ensure!(
        (1..=MAX_DESCRIPTION).contains(&tool.description.trim().chars().count()),
        "the description of {} has 1 to {MAX_DESCRIPTION} characters",
        tool.name
    );
    ensure!(
        tool.parameters["type"] == json!("object")
            && tool.parameters.to_string().len() <= MAX_SCHEMA,
        "the parameters of {} are a JSON schema with the type object and up to {MAX_SCHEMA} bytes",
        tool.name
    );
    Ok(())
}

/// The tools for the model. If two plugins have a tool with the same name, the first one counts.
pub(super) fn offered(providers: &[Provider]) -> Vec<Tool> {
    let mut found = Vec::<Tool>::new();
    for provider in providers {
        for tool in &provider.tools {
            let name = format!("{PREFIX}{}", tool.name);
            if found.len() < MAX_OFFERED && found.iter().all(|known| known.name != name) {
                found.push(Tool {
                    name: name.into(),
                    description: tf!(
                        "用户安装的插件“{}”的工具，每次使用都要用户确认。{}",
                        "A tool of the plugin “{}” of the user, who confirms each use. {}",
                        provider.name,
                        tool.description
                    ),
                    arguments: tool.parameters.clone(),
                });
            }
        }
    }
    found
}

/// Whether a call is meant for a plugin.
pub(super) fn is_plugin(call: &Call) -> bool {
    call.name.starts_with(PREFIX)
}

/// The plugin and the tool that a call means.
pub(super) fn find<'a>(
    providers: &'a [Provider],
    call: &Call,
) -> Option<(&'a Provider, &'a PluginTool)> {
    let name = call.name.strip_prefix(PREFIX)?;
    providers.iter().find_map(|provider| {
        let tool = provider.tools.iter().find(|tool| tool.name == name)?;
        Some((provider, tool))
    })
}

/// What the user decides about.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub plugin: String,
    pub tool: String,
    pub access: Access,
    /// All arguments, exactly as the plugin gets them.
    pub arguments: Value,
}

impl Request {
    pub(super) fn new(provider: &Provider, tool: &PluginTool, call: &Call) -> Result<Self> {
        ensure!(
            call.arguments.len() <= MAX_ARGUMENTS,
            tf!(
                "参数超过 {MAX_ARGUMENTS} 字节",
                "The arguments have more than {MAX_ARGUMENTS} bytes"
            )
        );
        let arguments = call.object().context(tr("参数不是有效的 JSON 对象"))?;
        let arguments = Value::Object(arguments);
        check_numbers(&arguments)?;
        Ok(Self {
            plugin: provider.name.clone(),
            tool: tool.name.clone(),
            access: provider.access.clone(),
            arguments,
        })
    }

    /// The arguments for the user. Characters that would hide something or change the direction of
    /// the text are written as escapes.
    pub fn shown(&self) -> String {
        let text = serde_json::to_string_pretty(&self.arguments);
        let mut shown = String::new();
        for c in text.unwrap_or_default().chars() {
            if c == '\n' || c == ' ' || !(c.is_control() || c.is_whitespace() || is_invisible(c)) {
                shown.push(c);
            } else {
                let mut units = [0; 2];
                for unit in c.encode_utf16(&mut units) {
                    shown.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
        shown
    }
}

fn is_invisible(c: char) -> bool {
    matches!(
        u32::from(c),
        0xad | 0x34f | 0x61c | 0x115f | 0x1160 | 0x17b4 | 0x17b5 | 0x180b..=0x180f
            | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x206f | 0x3164 | 0xfe00..=0xfe0f
            | 0xfeff | 0xffa0 | 0xfff0..=0xfffb | 0xe0000..=0xe0fff
    )
}

/// The plugin must get the numbers that the user has read.
fn check_numbers(value: &Value) -> Result<()> {
    match value {
        Value::Number(number) => {
            ensure!(
                is_exact(number),
                tr("参数中的数字过大或过于精确，请改用字符串")
            );
            Ok(())
        }
        Value::Array(values) => values.iter().try_for_each(check_numbers),
        Value::Object(fields) => fields.values().try_for_each(check_numbers),
        Value::Null | Value::Bool(_) | Value::String(_) => Ok(()),
    }
}

/// Whether JavaScript can hold this number. It has about 15 digits.
fn is_exact(number: &Number) -> bool {
    let text = number.to_string();
    let digits = text.split(['e', 'E']).next().unwrap_or_default();
    let digits = digits.chars().filter(char::is_ascii_digit).count();
    let is_small = |number: f64| number.abs() <= MAX_NUMBER;
    digits <= MAX_DIGITS && number.as_f64().is_some_and(is_small)
}

/// Hands a call to the plugin and waits for the result. Only for a call that the user has allowed.
/// The inner error is one of the plugin.
///
/// # Errors
/// Returns an error if the plugin is not there any more.
pub(super) async fn call(provider: &Provider, request: Request) -> Result<Result<String, String>> {
    let gone = || tr("插件已关闭，或没有在等待调用");
    let (answer, answered) = oneshot::channel();
    let job = Job {
        tool: request.tool,
        arguments: request.arguments,
        answer,
    };
    provider.calls.send(job).await.ok().context(gone())?;
    let result = answered.await.ok().context(gone())?;
    Ok(match result {
        Ok(text) => Ok(shorten(&text, MAX_RESULT)),
        Err(text) => Err(shorten(&text, MAX_RESULT)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str) -> Value {
        json!({"name": name, "description": "Does it", "parameters": {"type": "object"}})
    }

    fn call(name: &str, arguments: &str) -> Call {
        Call {
            id: "1".into(),
            name: name.into(),
            arguments: arguments.into(),
        }
    }

    #[test]
    fn test_should_only_accept_sound_tools_and_only_once() -> Result<()> {
        let shelf = Shelf::default();
        let desk = |id: &str| shelf.desk(id.into(), "One".into(), Access::default());
        for wrong in [
            json!([]),
            json!([tool("Send")]),
            json!([tool("a b")]),
            json!([tool("send"), tool("send")]),
            json!([{"name": "a", "description": " ", "parameters": {"type": "object"}}]),
            json!([{"name": "a", "description": "b", "parameters": {"type": "array"}}]),
            json!([{"name": "a", "description": "b", "parameters": {"type": "object"}, "x": 1}]),
            Value::Array((0..9).map(|index| tool(&format!("t{index}"))).collect()),
        ] {
            assert!(desk("one").register(wrong.clone()).is_err(), "{wrong}");
        }
        assert!(shelf.providers().is_empty());
        desk("one").register(json!([tool("send")]))?;
        assert!(desk("one").register(json!([tool("other")])).is_err());
        // Two plugins with the same tool: the first one counts, and a call reaches that one.
        desk("two").register(json!([tool("send"), tool("read")]))?;
        let found = shelf.providers();
        let names = offered(&found).into_iter().map(|tool| tool.name);
        assert_eq!(names.collect::<Vec<_>>(), ["plugin_send", "plugin_read"]);
        let (provider, _) = find(&found, &call("plugin_send", "{}")).context("not found")?;
        assert_eq!(provider.id, "one");
        assert!(find(&found, &call("run_query", "{}")).is_none());
        Ok(())
    }

    #[test]
    fn test_should_need_a_new_agreement_for_other_tools_or_access() -> Result<()> {
        let digest = |tools: Value, asked: &str| -> Result<String> {
            let shelf = Shelf::default();
            let access = Access {
                asked: asked.into(),
                ..Access::default()
            };
            shelf.desk("a".into(), "A".into(), access).register(tools)?;
            let found = shelf.providers();
            Ok(found.first().context("no plugin")?.digest.clone())
        };
        let agreed = digest(json!([tool("send")]), "{}")?;
        assert_eq!(digest(json!([tool("send")]), "{}")?, agreed);
        assert_ne!(digest(json!([tool("sent")]), "{}")?, agreed);
        assert_ne!(digest(json!([tool("send")]), "{network}")?, agreed);
        let shelf = Shelf::default();
        let desk = shelf.desk("a".into(), "A".into(), Access::default());
        desk.register(json!([tool("send")]))?;
        assert!(shelf.enabled(&BTreeMap::new()).is_empty());
        let old = BTreeMap::from([("a".to_owned(), "old".to_owned())]);
        assert!(shelf.enabled(&old).is_empty());
        Ok(())
    }

    #[test]
    fn test_should_show_the_arguments_as_the_plugin_gets_them() -> Result<()> {
        let shelf = Shelf::default();
        let desk = shelf.desk("a".into(), "A".into(), Access::default());
        desk.register(json!([tool("send")]))?;
        let found = shelf.providers();
        let request = |arguments: &str| {
            let call = call("plugin_send", arguments);
            let (provider, tool) = find(&found, &call).context("not found")?;
            Request::new(provider, tool, &call)
        };
        let hidden = "a\u{202e}b\u{200b}c\u{e0041}\u{3000}d e\n中";
        let shown = request(&json!({"text": hidden}).to_string())?.shown();
        assert!(
            shown.contains(r"a\u202eb\u200bc\udb40\udc41\u3000d e\n中"),
            "{shown}"
        );
        // The escapes mean the same.
        assert_eq!(serde_json::from_str::<Value>(&shown)?["text"], hidden);
        for exact in ["1", "-0.25", "123456789012345", "1e3", "1.50"] {
            assert!(request(&format!("{{\"n\": {exact}}}")).is_ok(), "{exact}");
        }
        for changed in ["9007199254740993", "0.12345678901234567", "1e400", "1e16"] {
            let arguments = format!("{{\"deep\": [{{\"n\": {changed}}}]}}");
            assert!(request(&arguments).is_err(), "{changed}");
        }
        assert!(request("[1]").is_err());
        let long = json!({"text": "x".repeat(MAX_ARGUMENTS)}).to_string();
        assert!(request(&long).is_err());
        Ok(())
    }
}
