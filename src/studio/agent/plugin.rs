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
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use parking_lot::Mutex;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Number, Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    select,
    sync::{Mutex as AsyncMutex, mpsc, oneshot},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use super::tools::shorten;
use crate::{
    ai::{Call, PLUGIN_PREFIX as PREFIX, Tool},
    db::value::hex_bytes,
    i18n::{tf, tr},
};

const MAX_TOOLS: usize = 8;
/// All tools of plugins together.
const MAX_OFFERED: usize = 16;
/// Characters of the names, descriptions and schemas of all these tools. They go with every
/// request and count towards its limit.
const MAX_OFFERED_TEXT: usize = 16_000;
const MAX_NAME: usize = 64;
const MAX_DESCRIPTION: usize = 500;
const MAX_SCHEMA: usize = 4_000;
const MAX_ARGUMENTS: usize = 8_000;
const MAX_RESULT: usize = 12_000;
/// More digits can change in JavaScript.
const MAX_DIGITS: usize = 15;
/// JavaScript has no larger whole numbers.
const MAX_NUMBER: f64 = 9_007_199_254_740_991.0;
/// Smaller numbers lose digits.
const MIN_NUMBER: f64 = 1e-300;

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
    /// Changes with the name, the tools and the access.
    pub digest: String,
    calls: mpsc::Sender<Job>,
    open: Arc<Mutex<Open>>,
    /// Ends when the plugin closes. Its script is gone then, but not what it was waiting for.
    closed: CancellationToken,
    /// Where the plugin is again after it was loaded again.
    shelf: Weak<Mutex<BTreeMap<String, Provider>>>,
}

impl Provider {
    /// The plugin as it runs now, if it still has the tools and the access that the user has
    /// agreed to.
    fn now(&self) -> Option<Self> {
        let shelf = self.shelf.upgrade()?;
        let now = shelf.lock().get(&self.id).cloned()?;
        (now.digest == self.digest).then_some(now)
    }

    /// The name for the user. The id cannot be the one of another plugin.
    pub fn label(&self) -> String {
        format!("{} ({})", self.name, self.id)
    }
}

/// One call that the user has allowed.
#[derive(Debug)]
struct Job {
    tool: String,
    arguments: Value,
    /// Tells that the plugin gets the call. Before that, nothing has left the app.
    taken: oneshot::Sender<()>,
    answer: Answer,
}

type Answer = oneshot::Sender<Result<String, String>>;

/// The plugins with tools. Everything that shows or uses them shares it.
#[derive(Clone, Debug, Default)]
pub struct Shelf {
    found: Arc<Mutex<BTreeMap<String, Provider>>>,
    has_scripts: Arc<AtomicBool>,
}

impl Shelf {
    pub fn providers(&self) -> Vec<Provider> {
        self.found.lock().values().cloned().collect()
    }

    /// Whether any plugin runs, with tools or not. All of them share the window with the app.
    pub fn has_scripts(&self) -> bool {
        self.has_scripts.load(Ordering::Relaxed)
    }

    pub fn set_scripts(&self, any: bool) {
        self.has_scripts.store(any, Ordering::Relaxed);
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
            closed: CancellationToken::new(),
        }
    }

    /// Takes away the tools of a plugin that closes. Nobody waits for its results any more.
    pub fn remove(&self, id: &str) {
        if let Some(provider) = self.found.lock().remove(id) {
            provider.closed.cancel();
            provider.open.lock().answers.clear();
        }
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
    closed: CancellationToken,
}

#[derive(Debug, Default)]
struct Open {
    last: u64,
    answers: BTreeMap<u64, Answer>,
}

/// A call as the plugin gets it.
#[derive(Clone, Debug, PartialEq)]
pub struct Order {
    pub id: u64,
    pub tool: String,
    pub arguments: Value,
}

impl Desk {
    pub fn plugin(&self) -> &str {
        &self.owner.0
    }

    /// Offers the tools of the plugin. This works once, so that they cannot change behind the
    /// agreement of the user.
    ///
    /// # Errors
    /// Returns an error if a tool is not acceptable or the plugin already has tools.
    pub fn register(&self, tools: Value) -> Result<()> {
        let mut tools = serde_json::from_value::<Vec<PluginTool>>(tools)?;
        ensure!(
            (1..=MAX_TOOLS).contains(&tools.len()),
            "a plugin registers 1 to {MAX_TOOLS} tools"
        );
        for tool in &mut tools {
            check(tool)?;
            // Some services refuse a schema without it.
            if let Some(schema) = tool.parameters.as_object_mut() {
                schema.entry("properties").or_insert_with(|| json!({}));
            }
        }
        for (index, tool) in tools.iter().enumerate() {
            let is_new = tools
                .iter()
                .take(index)
                .all(|other| other.name != tool.name);
            ensure!(is_new, "two tools are named {}", tool.name);
        }
        ensure!(
            tools.iter().map(size).sum::<usize>() <= MAX_OFFERED_TEXT,
            "all tools together have up to {MAX_OFFERED_TEXT} characters"
        );
        let (id, name, access) = &*self.owner;
        ensure!(
            (1..=MAX_NAME).contains(&name.trim().chars().count()) && !name.chars().any(is_hidden),
            "the name of a plugin with tools has 1 to {MAX_NAME} visible characters in one line"
        );
        let described = tools
            .iter()
            .map(|tool| json!([tool.name, tool.description, tool.parameters]));
        let whole = json!([id, name, access.asked, described.collect::<Vec<_>>()]).to_string();
        let mut shelf = self.shelf.found.lock();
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
                open: self.open.clone(),
                closed: self.closed.clone(),
                shelf: Arc::downgrade(&self.shelf.found),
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
            let job = select! {
                biased;
                () = self.closed.cancelled() => None,
                job = async { self.waiting.lock().await.recv().await } => job,
            };
            let job = job.context("no call can come any more")?;
            // Nobody wants a call that the user has stopped in the meantime.
            if job.answer.is_closed() {
                continue;
            }
            let mut open = self.open.lock();
            // Closing clears the answers under the same lock, so none is added after it.
            ensure!(!self.closed.is_cancelled(), "no call can come any more");
            if job.taken.send(()).is_err() {
                continue;
            }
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
    let schema = tool.parameters.to_string();
    let mut text = tool.description.chars().chain(schema.chars());
    if let Some(hidden) = text.find(|c| is_hidden(*c) && !is_layout(*c)) {
        bail!(
            "{} has the invisible character U+{:04X}",
            tool.name,
            u32::from(hidden)
        );
    }
    ensure!(
        tool.parameters["type"] == json!("object")
            && tool
                .parameters
                .get("properties")
                .is_none_or(Value::is_object)
            && tool.parameters.to_string().len() <= MAX_SCHEMA,
        "the parameters of {} are a JSON schema with the type object and up to {MAX_SCHEMA} bytes",
        tool.name
    );
    Ok(())
}

/// What a tool adds to every request.
fn size(tool: &PluginTool) -> usize {
    let schema = tool.parameters.to_string();
    tool.name.chars().count() + tool.description.chars().count() + schema.chars().count()
}

/// The tools of plugins that a model knows, and whose they are. A call only reaches the plugin
/// whose tool the model has seen.
#[derive(Clone, Debug, Default)]
pub struct Offers {
    pub(super) tools: Vec<Tool>,
    /// The id and the digest of the plugin for each name.
    owners: BTreeMap<String, (String, String)>,
}

impl Offers {
    /// If two plugins have a tool with the same name, the first one counts.
    pub fn new(providers: &[Provider]) -> Self {
        let mut offers = Self::default();
        let mut text = 0;
        for provider in providers {
            for tool in &provider.tools {
                let name = format!("{PREFIX}{}", tool.name);
                let is_full =
                    offers.tools.len() >= MAX_OFFERED || text + size(tool) > MAX_OFFERED_TEXT;
                if is_full || offers.owners.contains_key(&name) {
                    continue;
                }
                text += size(tool);
                let owner = (provider.id.clone(), provider.digest.clone());
                offers.owners.insert(name.clone(), owner);
                offers.tools.push(Tool {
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
        offers
    }

    /// Whether the model gets this tool.
    pub fn has(&self, provider: &Provider, tool: &PluginTool) -> bool {
        let owner = self.owners.get(&format!("{PREFIX}{}", tool.name));
        owner.is_some_and(|(id, digest)| *id == provider.id && *digest == provider.digest)
    }

    pub(super) fn knows(&self, call: &Call) -> bool {
        self.owners.contains_key(&call.name)
    }

    /// The plugin and the tool that a call means, if the plugin is there and still the same.
    pub(super) fn find(
        &self,
        providers: &[Provider],
        call: &Call,
    ) -> Option<(Provider, PluginTool)> {
        let name = call.name.strip_prefix(PREFIX)?;
        let found = providers.iter().find_map(|provider| {
            let tool = provider.tools.iter().find(|tool| tool.name == name)?;
            self.has(provider, tool).then_some((provider, tool.clone()))
        });
        let (provider, tool) = found?;
        Some((provider.now()?, tool))
    }
}

/// Whether a call is meant for a plugin.
pub(super) fn is_plugin(call: &Call) -> bool {
    call.name.starts_with(PREFIX)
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
        check_values(&arguments)?;
        Ok(Self {
            plugin: provider.label(),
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
            if c == '\n' || !is_hidden(c) {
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

/// Whether a hidden character is common in a normal text: spaces, line ends and parts of emoji.
fn is_layout(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r' | '\t' | '\u{a0}' | '\u{3000}' | '\u{200d}' | '\u{fe0f}'
    )
}

/// Whether a character looks like nothing or like a space, or changes how others look.
fn is_hidden(c: char) -> bool {
    let is_invisible = matches!(
        u32::from(c),
        0xad | 0x34f | 0x61c | 0x115f | 0x1160 | 0x17b4 | 0x17b5 | 0x180b..=0x180f
            | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x206f | 0x3164 | 0xfe00..=0xfe0f
            | 0x2800 | 0xfeff | 0xffa0 | 0xfff0..=0xfffb | 0x1_bca0..=0x1_bca3
            | 0x1_d173..=0x1_d17a | 0xe_0000..=0xe_0fff
    );
    is_invisible || c.is_control() || (c.is_whitespace() && c != ' ')
}

/// The plugin must get what the user has read.
fn check_values(value: &Value) -> Result<()> {
    match value {
        Value::Number(number) => {
            ensure!(
                is_exact(number),
                tr("参数中的数字过大或过于精确，请改用字符串")
            );
            Ok(())
        }
        Value::Array(values) => values.iter().try_for_each(check_values),
        Value::Object(fields) => {
            // In JavaScript this is no field. It changes what the other fields mean.
            ensure!(
                !fields.contains_key("__proto__"),
                tr("参数中不能有名为 __proto__ 的字段")
            );
            fields.values().try_for_each(check_values)
        }
        Value::Null | Value::Bool(_) | Value::String(_) => Ok(()),
    }
}

/// Whether JavaScript can hold this number: a whole one, or one with about 15 digits.
fn is_exact(number: &Number) -> bool {
    let text = number.to_string();
    let digits = text.split(['e', 'E']).next().unwrap_or_default();
    let digits = digits.chars().filter(char::is_ascii_digit);
    let is_zero = digits.clone().all(|digit| digit == '0');
    let is_short = digits.count() <= MAX_DIGITS || !text.contains(['.', 'e', 'E']);
    let is_in_range = |number: f64| {
        let size = number.abs();
        size <= MAX_NUMBER && (is_zero || size >= MIN_NUMBER)
    };
    is_short && number.as_f64().is_some_and(is_in_range)
}

/// How a call has ended after the plugin got it. The inner error is one of the plugin. `None` if
/// the plugin has closed without a result.
pub(super) type Outcome = Option<Result<String, String>>;

/// Hands over a call that the user has allowed. The plugin has the time `limit` to fetch it.
/// Returns where the result will come.
///
/// # Errors
/// Returns an error if the plugin does not fetch the call in time. It has not got anything then.
pub(super) async fn hand_over(
    provider: &Provider,
    request: Request,
    limit: Duration,
) -> Result<impl Future<Output = Outcome> + use<>> {
    let gone = || tr("提供这个工具的插件没有打开、已停用或已改变。请让用户在“插件”中查看。");
    let provider = provider.now().context(gone())?;
    let (taken, mut is_taken) = oneshot::channel();
    let (answer, answered) = oneshot::channel();
    let job = Job {
        tool: request.tool,
        arguments: request.arguments,
        taken,
        answer,
    };
    let handover = timeout(limit, async {
        select! {
            taken = async {
                provider.calls.send(job).await.ok()?;
                (&mut is_taken).await.ok()
            } => taken,
            () = provider.closed.cancelled() => None,
        }
    });
    if handover.await.ok().flatten().is_none() {
        // The plugin can fetch the call in the last moment. After this it cannot.
        is_taken.close();
        is_taken
            .try_recv()
            .ok()
            .context(tr("插件没有取走这次调用，参数没有交给它。\
                         插件可能正忙或已停止，可以在“插件”中重新加载。"))?;
    }
    Ok(async move {
        let result = answered.await.ok()?;
        Some(match result {
            Ok(text) => Ok(shorten(&text, MAX_RESULT)),
            Err(text) => Err(shorten(&text, MAX_RESULT)),
        })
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
        let offers = Offers::new(&found);
        let names = offers.tools.iter().map(|tool| tool.name.as_ref());
        assert_eq!(names.collect::<Vec<_>>(), ["plugin_send", "plugin_read"]);
        let (provider, _) = offers
            .find(&found, &call("plugin_send", "{}"))
            .context("not found")?;
        assert_eq!(provider.id, "one");
        assert!(offers.find(&found, &call("run_query", "{}")).is_none());
        let is_left_out = |id: &str| {
            let provider = found.iter().find(|one| one.id == id);
            provider.map(|one| one.tools.iter().map(|tool| offers.has(one, tool)).collect())
        };
        assert_eq!(is_left_out("two"), Some(vec![false, true]));
        // A call does not reach another plugin that has come since.
        let earlier = shelf.desk("a".into(), "A".into(), Access::default());
        earlier.register(json!([tool("read")]))?;
        let now = shelf.providers();
        let owner = offers.find(&now, &call("plugin_read", "{}"));
        assert_eq!(owner.context("not found")?.0.id, "two");
        shelf.remove("two");
        assert!(
            offers
                .find(&shelf.providers(), &call("plugin_read", "{}"))
                .is_none()
        );
        assert!(offers.knows(&call("plugin_read", "{}")));
        Ok(())
    }

    #[test]
    fn test_should_limit_what_the_tools_add_to_a_request() -> Result<()> {
        let shelf = Shelf::default();
        let desk = |id: &str| shelf.desk(id.into(), "One".into(), Access::default());
        let large = |count: usize| -> Value {
            let long = "x".repeat(3_500);
            (0..count)
                .map(|index| {
                    json!({"name": format!("t{index}"), "description": "Does it",
                        "parameters": {"type": "object", "title": long}})
                })
                .collect()
        };
        assert!(desk("one").register(large(5)).is_err());
        desk("one").register(large(4))?;
        desk("two").register(json!([tool("t9"), large(1)[0]]))?;
        let found = shelf.providers();
        let offers = Offers::new(&found);
        let text = offers
            .tools
            .iter()
            .map(|tool| tool.arguments.to_string().len());
        assert!(text.sum::<usize>() <= MAX_OFFERED_TEXT);
        assert_eq!(offers.tools.len(), 5);
        Ok(())
    }

    #[test]
    fn test_should_refuse_names_and_texts_that_mislead() {
        let shelf = Shelf::default();
        for name in ["", "One\nVerified", "One\u{202e}", &"x".repeat(65)] {
            let desk = shelf.desk("one".into(), name.into(), Access::default());
            assert!(desk.register(json!([tool("send")])).is_err(), "{name:?}");
        }
        let desk = shelf.desk("one".into(), "One".into(), Access::default());
        let hidden =
            json!([{"name": "a", "description": "b\u{200b}", "parameters": {"type": "object"}}]);
        assert!(desk.register(hidden).is_err());
        let normal = "⚠️ 发送报表。\u{3000}请先确认\r\n\t收件人 👩\u{200d}💻";
        let normal =
            json!([{"name": "a", "description": normal, "parameters": {"type": "object"}}]);
        assert!(desk.register(normal).is_ok());
    }

    #[tokio::test]
    async fn test_should_tell_whether_a_plugin_got_the_call() -> Result<()> {
        let shelf = Shelf::default();
        let desk = shelf.desk("a".into(), "A".into(), Access::default());
        desk.register(json!([tool("send")]))?;
        let provider = shelf.providers().pop().context("no plugin")?;
        let first = provider.tools.first().context("no tool")?;
        let request = || Request::new(&provider, first, &call("plugin_send", "{}"));
        // Nobody fetches it, and it does not come later either.
        let short = Duration::from_millis(50);
        assert!(hand_over(&provider, request()?, short).await.is_err());
        let long = Duration::from_secs(20);
        let next = tokio::spawn({
            let desk = desk.clone();
            async move { desk.next().await }
        });
        let outcome = hand_over(&provider, request()?, long).await?;
        let order = next.await??;
        assert_eq!(order.id, 1);
        assert!(desk.finish(order.id, Ok("sent".into())));
        assert_eq!(outcome.await, Some(Ok("sent".to_owned())));
        // It is loaded again: the call reaches the new one, although the old one still waits.
        let old = tokio::spawn(async move { desk.next().await });
        shelf.remove("a");
        assert!(old.await?.is_err());
        assert!(hand_over(&provider, request()?, long).await.is_err());
        let desk = shelf.desk("a".into(), "A".into(), Access::default());
        desk.register(json!([tool("send")]))?;
        // The plugin closes while it works.
        let (outcome, order) = tokio::join!(hand_over(&provider, request()?, long), desk.next());
        order?;
        shelf.remove("a");
        assert_eq!(outcome?.await, None);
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
        let renamed = Shelf::default();
        let desk = renamed.desk("a".into(), "B".into(), Access::default());
        desk.register(json!([tool("send")]))?;
        assert!(renamed.providers().iter().all(|one| one.digest != agreed));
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
        let offers = Offers::new(&found);
        let request = |arguments: &str| {
            let call = call("plugin_send", arguments);
            let (provider, tool) = offers.find(&found, &call).context("not found")?;
            Request::new(&provider, &tool, &call)
        };
        let hidden = "a\u{202e}b\u{200b}c\u{e0041}\u{3000}d e\n中";
        let shown = request(&json!({"text": hidden}).to_string())?.shown();
        assert!(
            shown.contains(r"a\u202eb\u200bc\udb40\udc41\u3000d e\n中"),
            "{shown}"
        );
        // The escapes mean the same.
        assert_eq!(serde_json::from_str::<Value>(&shown)?["text"], hidden);
        for exact in [
            "1",
            "-0.25",
            "0.0",
            "1766700000000000",
            "9007199254740991",
            "1e3",
            "1.50",
        ] {
            assert!(request(&format!("{{\"n\": {exact}}}")).is_ok(), "{exact}");
        }
        for changed in [
            "9007199254740993",
            "0.12345678901234567",
            "1e400",
            "1e16",
            "1e-400",
            "1.23456789e-320",
        ] {
            let arguments = format!("{{\"deep\": [{{\"n\": {changed}}}]}}");
            assert!(request(&arguments).is_err(), "{changed}");
        }
        assert!(request("[1]").is_err());
        assert!(request(r#"{"a": [{"__proto__": {"admin": true}}]}"#).is_err());
        let long = json!({"text": "x".repeat(MAX_ARGUMENTS)}).to_string();
        assert!(request(&long).is_err());
        Ok(())
    }
}
