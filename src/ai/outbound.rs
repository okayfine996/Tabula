//! The text that leaves the computer. [`Outbound::check`] is the only way to make it, so no request
//! can skip the check for credentials.
use std::{
    fmt,
    sync::{Arc, LazyLock},
};

use regex::Regex;
use serde::Serialize;
use thiserror::Error;

use super::{
    picture::Picture,
    tools::{Call, Original, PLUGIN_PREFIX, Tool},
};
use crate::{
    engine::redis::driver::draft_has_credentials,
    i18n::{by_locale, tf, tr},
};

const MAX_CHARS: usize = 64_000;
/// What a picture counts for. A large one costs a model about as much as this many characters.
const PICTURE_CHARS: usize = 5_000;

static SECRET: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
    Regex::new(
        r#"(?ix)
    \b(?:postgres(?:ql)?|mysql|mariadb|redis[s]?|mongodb(?:\+srv)?|sqlserver|mssql|clickhouses?|odbc|https?)://[^\s:/@]*:[^\s/@]+@
    | \b[a-z0-9_.-]*(?:password|passphrase|passwd|pwd|secret|api[_-]?key|(?:secret[_-]?)?access[_-]?key|access[_-]?token|auth[_-]?token)\b["']?\s*(?:=|:)\s*["']?[^\s;:'"$?]+
    | \b(?:password|identified\s+by)\s+['"][^'"]+['"]
    | \bauthorization:\s*(?:bearer|basic)\s+\S+
    | <[a-z0-9_:.-]*(?:password|passphrase|passwd|secret|api[_-]?key|token)>\s*[^<\s]+
    | \b(?-i:sk-(?:ant|proj|svcacct|admin)-[A-Za-z0-9_-]{20,}|sk-[A-Za-z0-9]{32,}|gh[opsur]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{30,}|AKIA[0-9A-Z]{16})
    | -----BEGIN\s+(?:[A-Z]+\s+)*PRIVATE\s+KEY-----
    "#,
    )
});

/// Who wrote a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

/// A message as it is sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

/// A message that is not checked yet.
#[derive(Clone, Debug)]
pub enum Say {
    User(Vec<Part>),
    /// A reply of the model, with the tools that it asked for.
    Assistant {
        text: Vec<Part>,
        calls: Vec<Call>,
        original: Option<Original>,
    },
    /// The results of the calls in the message before, each with the id of its call.
    Results(Vec<(String, Part)>),
}

impl Say {
    fn parts(&self) -> Vec<&Part> {
        match self {
            Self::User(parts) | Self::Assistant { text: parts, .. } => parts.iter().collect(),
            Self::Results(results) => results.iter().map(|(_, part)| part).collect(),
        }
    }
}

/// A checked message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    User {
        text: String,
        /// They come before the text, which names them in their order.
        pictures: Vec<Arc<Picture>>,
    },
    Assistant {
        text: String,
        calls: Vec<Call>,
        original: Option<Original>,
    },
    Results(Vec<(String, String)>),
}

/// Where a part of a message comes from, to tell the user what to change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PartSource {
    System,
    Instruction,
    Question,
    Sql,
    /// The structure of the named table.
    Table(String),
    /// Local editor diagnostics explicitly quoted by the user.
    Diagnostics,
    /// What the database said when a query failed.
    Failure,
    /// An explain plan.
    Plan,
    /// The message with this number, counted from 1.
    History(usize),
    /// What a step of the agent returned.
    Step(String),
    /// A file or a picture of the user.
    Attachment(String),
}

impl PartSource {
    /// Redis commands carry passwords without a name for them. Only text that a person wrote is
    /// checked for them, because a column can be called `auth`.
    fn may_hold_commands(&self) -> bool {
        matches!(
            self,
            Self::Instruction | Self::Question | Self::Sql | Self::Attachment(_)
        )
    }
}

impl fmt::Display for PartSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::System => f.write_str(tr("系统指令")),
            Self::Instruction => f.write_str(tr("操作指令")),
            Self::Question => f.write_str(tr("问题")),
            Self::Sql => f.write_str("SQL"),
            Self::Diagnostics => f.write_str(by_locale("SQL 诊断", "SQL diagnostics")),
            Self::Failure => f.write_str(tr("错误信息")),
            Self::Plan => f.write_str(tr("执行计划")),
            Self::Table(name) => f.write_str(&tf!("表 {name} 的结构", "The structure of {name}")),
            Self::History(n) => f.write_str(&tf!("对话历史第 {n} 条", "History message {n}")),
            Self::Attachment(name) => f.write_str(&tf!("附件 {name}", "Attachment {name}")),
            Self::Step(name) => f.write_str(&tf!("步骤“{name}”的结果", "The result of “{name}”")),
        }
    }
}

/// A piece of a message, with the heading that separates it from the piece before.
#[derive(Clone, Debug)]
pub struct Part {
    source: PartSource,
    heading: &'static str,
    text: String,
    picture: Option<Arc<Picture>>,
    /// It came with a question, and the question means nothing without it.
    belongs: bool,
}

impl Part {
    pub fn new(source: PartSource, text: impl Into<String>) -> Self {
        Self {
            source,
            heading: "",
            text: text.into(),
            picture: None,
            belongs: false,
        }
    }

    /// A picture. The text around it only names it.
    pub fn picture(picture: Arc<Picture>) -> Self {
        let name = picture.name().to_owned();
        Self {
            picture: Some(picture),
            ..Self::new(PartSource::Attachment(name.clone()), name)
        }
    }

    /// Marks what the user has added to a question.
    pub fn with_question(mut self) -> Self {
        self.belongs = true;
        self
    }

    pub fn is_with_question(&self) -> bool {
        self.belongs
    }

    pub fn as_picture(&self) -> Option<&Arc<Picture>> {
        self.picture.as_ref()
    }

    /// How much of the room in a request it takes, in characters.
    pub fn weight(&self) -> usize {
        let picture = self.picture.as_ref().map_or(0, |_| PICTURE_CHARS);
        self.text.chars().count() + picture
    }

    pub fn source(&self) -> &PartSource {
        &self.source
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Puts `heading` before the text. It does not count for the line numbers in errors.
    pub fn after(mut self, heading: &'static str) -> Self {
        self.heading = heading;
        self
    }

    /// The first line that may hold a credential, counted from 1.
    pub fn credential_line(&self) -> Option<usize> {
        credential_line(&self.text, self.source.may_hold_commands())
    }
}

/// Why text was not accepted. The messages never repeat the text.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum OutboundError {
    #[error("{}", tf!(
        "{part}的第 {line} 行可能包含凭据，请先移除",
        "{part}, line {line}, may contain a credential. Remove it first"
    ))]
    Credential { part: PartSource, line: usize },
    #[error("{}", tr("发送内容超过 64,000 个字符，请减少表结构或关闭对话历史"))]
    TooLong,
    #[error("{}", tr("没有可发送的内容"))]
    Empty,
}

/// Checked text, ready to be shown and sent.
#[derive(Clone, PartialEq, Eq)]
pub struct Outbound {
    system: String,
    tools: Vec<Tool>,
    items: Vec<Item>,
    /// Where the parts come from.
    sources: Vec<PartSource>,
}

impl Outbound {
    /// Limit on the weighted character count of a single request.
    pub(crate) const CHAR_LIMIT: usize = MAX_CHARS;

    /// Compare the same weighted character count used by validation with the local request budget.
    pub(crate) fn reaches_budget(&self, percent: u8) -> bool {
        self.chars().saturating_mul(100) >= MAX_CHARS.saturating_mul(usize::from(percent))
    }

    /// Checks every part, then joins the parts of each message.
    ///
    /// # Errors
    /// Returns an error if a part may hold a credential, if the text is longer than 64,000
    /// characters or if the last message is empty.
    pub fn check(system: String, messages: Vec<(Role, Vec<Part>)>) -> Result<Self, OutboundError> {
        let says = messages.into_iter().map(|(role, parts)| match role {
            Role::User => Say::User(parts),
            Role::Assistant => Say::Assistant {
                text: parts,
                calls: Vec::new(),
                original: None,
            },
        });
        Self::converse(system, Vec::new(), says.collect())
    }

    /// Checks a conversation in which the model can ask for tools.
    ///
    /// # Errors
    /// The same as [`Outbound::check`].
    pub fn converse(
        system: String,
        tools: Vec<Tool>,
        says: Vec<Say>,
    ) -> Result<Self, OutboundError> {
        let system = Part::new(PartSource::System, system);
        for part in std::iter::once(&system).chain(says.iter().flat_map(Say::parts)) {
            if let Some(line) = part.credential_line() {
                return Err(OutboundError::Credential {
                    part: part.source.clone(),
                    line,
                });
            }
        }
        for (number, say) in (1..).zip(&says) {
            if let Say::Assistant { calls, .. } = say
                && calls
                    .iter()
                    .any(|call| credential_line(&call.arguments, false).is_some())
            {
                return Err(OutboundError::Credential {
                    part: PartSource::History(number),
                    line: 1,
                });
            }
        }
        let sources = says
            .iter()
            .flat_map(Say::parts)
            .map(|part| part.source.clone())
            .collect();
        let items = says.into_iter().map(Item::from).collect::<Vec<_>>();
        let empty = match items.last() {
            Some(Item::User { text, .. } | Item::Assistant { text, .. }) => text.trim().is_empty(),
            Some(Item::Results(results)) => results.is_empty(),
            None => true,
        };
        if empty {
            return Err(OutboundError::Empty);
        }
        let checked = Self {
            system: system.text,
            tools,
            items,
            sources,
        };
        if checked.chars() > MAX_CHARS {
            return Err(OutboundError::TooLong);
        }
        Ok(checked)
    }

    /// Adds a step to the text of a record. It was handed over already, so nothing is checked.
    pub(super) fn add_step(&mut self, call: Call, result: String) {
        self.sources.push(PartSource::Step(call.name.clone()));
        let id = call.id.clone();
        self.items.push(Item::Assistant {
            text: String::new(),
            calls: vec![call],
            original: None,
        });
        self.items.push(Item::Results(vec![(id, result)]));
    }

    /// Everything that is sent, for the user to read.
    pub fn transcript(&self) -> String {
        let mut text = tf!("系统指令\n{}", "System instructions\n{}", self.system);
        if !self.tools.is_empty() {
            text.push_str(tr("\n\n可用工具"));
            for tool in &self.tools {
                text.push_str(&format!("\n{}: {}", tool.name, tool.description));
                // Ours are always the same. The schema of a plugin is a text from outside.
                if tool.name.starts_with(PLUGIN_PREFIX) {
                    text.push_str(&format!("\n{}", tool.arguments));
                }
            }
        }
        for item in &self.items {
            match item {
                Item::User {
                    text: content,
                    pictures,
                } => {
                    text.push_str(tr("\n\n用户\n"));
                    text.push_str(content);
                    if !pictures.is_empty() {
                        text.push_str(tr("\n（图片随此消息发送。Tabula 无法检查图片中的内容）"));
                    }
                }
                Item::Assistant {
                    text: content,
                    calls,
                    original,
                } => {
                    text.push_str(tr("\n\n助手\n"));
                    text.push_str(content);
                    for call in calls {
                        text.push_str(&format!("\n{} {}", call.name, call.sent_arguments()));
                    }
                    if original.is_some() {
                        text.push_str(tr("\n（此回复附带的服务数据原样送回）"));
                    }
                }
                Item::Results(results) => {
                    for (_, content) in results {
                        text.push_str(tr("\n\n步骤结果\n"));
                        text.push_str(content);
                    }
                }
            }
        }
        text
    }

    /// The categories of the content in the order in which they are sent, such as the question or
    /// the structure of a table. Instructions that come with the app are left out.
    pub fn contents(&self) -> Vec<String> {
        let mut contents = Vec::new();
        let (mut history, mut steps) = (0_usize, 0_usize);
        for source in &self.sources {
            match source {
                PartSource::System | PartSource::Instruction => {}
                PartSource::History(_) => history += 1,
                PartSource::Step(_) => steps += 1,
                source => contents.push(source.to_string()),
            }
        }
        if steps > 0 {
            contents.push(tf!("{steps} 个步骤的结果", "Results of steps ({steps})"));
        }
        if history > 0 {
            contents.push(tf!("{history} 条对话历史", "History messages ({history})"));
        }
        contents
    }

    pub(crate) fn chars(&self) -> usize {
        let tools = self.tools.iter().map(|tool| {
            tool.name.len() + tool.description.chars().count() + tool.arguments.to_string().len()
        });
        let items = self.items.iter().map(Item::chars);
        self.system.chars().count() + tools.chain(items).sum::<usize>()
    }

    /// The pictures of all messages.
    pub(super) fn pictures(&self) -> impl Iterator<Item = &Arc<Picture>> {
        self.items.iter().flat_map(|item| match item {
            Item::User { pictures, .. } => pictures.as_slice(),
            Item::Assistant { .. } | Item::Results(_) => &[],
        })
    }

    pub fn system(&self) -> &str {
        &self.system
    }

    pub fn tools(&self) -> &[Tool] {
        &self.tools
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// The question as it is sent, if the last message is one.
    pub fn question(&self) -> Option<Message> {
        match self.items.last()? {
            Item::User { text: content, .. } => Some(Message {
                role: Role::User,
                content: content.clone(),
            }),
            Item::Assistant { .. } | Item::Results(_) => None,
        }
    }
}

fn join(parts: &[Part]) -> String {
    parts
        .iter()
        .flat_map(|part| [part.heading, part.text.as_str()])
        .collect()
}

/// Names every picture with the number that it has in the message.
fn user(parts: Vec<Part>) -> Item {
    let (mut text, mut pictures) = (String::new(), Vec::new());
    for part in parts {
        if let Some(picture) = part.picture {
            let (width, height) = picture.size();
            pictures.push(picture);
            text.push_str(&tf!(
                "\n\n[用户附加的图片 {}：{}，{width} × {height}]",
                "\n\n[Picture {} from the user: {}, {width} × {height}]",
                pictures.len(),
                part.text
            ));
        } else {
            text.push_str(part.heading);
            text.push_str(&part.text);
        }
    }
    Item::User { text, pictures }
}

impl From<Say> for Item {
    fn from(say: Say) -> Self {
        match say {
            Say::User(parts) => user(parts),
            Say::Assistant {
                text,
                calls,
                original,
            } => Self::Assistant {
                text: join(&text),
                calls,
                original,
            },
            Say::Results(results) => Self::Results(
                results
                    .into_iter()
                    .map(|(id, part)| (id, join(&[part])))
                    .collect(),
            ),
        }
    }
}

impl Item {
    fn chars(&self) -> usize {
        match self {
            Self::User { text, pictures } => text.chars().count() + pictures.len() * PICTURE_CHARS,
            // The thoughts in the original come from the service, which limits them itself.
            Self::Assistant { text, calls, .. } => {
                let calls = calls.iter().map(|call| call.arguments.chars().count());
                text.chars().count() + calls.sum::<usize>()
            }
            Self::Results(results) => results.iter().map(|(_, text)| text.chars().count()).sum(),
        }
    }
}

impl fmt::Debug for Outbound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Outbound")
            .field("items", &self.items.len())
            .finish_non_exhaustive()
    }
}

fn credential_line(text: &str, commands: bool) -> Option<usize> {
    let named = match SECRET.as_ref() {
        Ok(pattern) => pattern.find(text).map(|found| found.start()),
        Err(_) => Some(0),
    };
    if let Some(start) = named {
        let before = text.get(..start).unwrap_or_default();
        return Some(before.matches('\n').count() + 1);
    }
    if !commands {
        return None;
    }
    let line = text.lines().position(|line| {
        // `HELLO` signs in only with `AUTH`. Without it, the line is a greeting.
        let words = line.trim_start().to_ascii_lowercase();
        draft_has_credentials(line) && (!words.starts_with("hello") || words.contains("auth"))
    });
    Some(line? + 1)
}

/// Detect common accidental pastes. The full user review is still required.
pub fn contains_credential(text: &str) -> bool {
    credential_line(text, true).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_detect_credentials_but_not_column_names() {
        for txt in [
            "sk-ant-api03-abcdefghijklmnopqrstuvwxyz",
            "AUTH test123",
            "sshpassword=test",
            "ssh-passphrase=long",
            "postgres://app@db/main?sshpassphrase=abc",
            "clickhouses://reader:token@analytics/web",
            "odbc://qa:pw@localhost/dsn",
            "mysql://test:some@local/main",
            "SET PASSWORD = 'hello'",
            "CREATE USER test IDENTIFIED BY 'k'",
            "ALTER ROLE user PASSWORD 'pass'",
            "Authorization: Bearer private",
            "api_key: abc",
            "environment:\n  POSTGRES_PASSWORD: hunter2",
            "DB_PASSWORD=hunter2",
            r#"{"client_secret": "abc"}"#,
            "aws_secret_access_key = abc",
            "<db:password>x</db:password>",
            "-----BEGIN ENCRYPTED PRIVATE KEY-----",
            "redis://:pw@host/0",
        ] {
            assert!(contains_credential(txt), "{txt}");
        }
        assert!(!contains_credential(
            "SELECT password, secret FROM tbl WHERE api_key = :key"
        ));
        for text in [
            "SELECT password_hash, reset_token FROM users",
            "UPDATE users SET password_reset_at = now()",
            "tokens: 12, monkey: 3",
            "SK-2024-WAREHOUSE-NORTH-000123",
            "https://example.com/sk-zakladne-skoly-bratislava-nove-mesto",
        ] {
            assert!(!contains_credential(text), "{text}");
        }
        assert!(!contains_credential("Hello, which tables hold orders?"));
        assert!(contains_credential("HELLO 3 AUTH user secret-value"));
    }

    #[test]
    fn test_should_name_the_part_and_line_of_a_credential() {
        use PartSource::{History, Instruction, Question, Sql, System, Table};
        let secret = "first\nsecond\npassword = hunter2";
        for source in [Instruction, Question, Sql, Table("t".into()), History(2)] {
            let part = Part::new(source.clone(), secret).after("\n\nheading\n");
            let last = Part::new(Question, "hello");
            let error = Outbound::check(
                "system".into(),
                vec![(Role::User, vec![part]), (Role::User, vec![last])],
            )
            .err();
            assert_eq!(
                error,
                Some(OutboundError::Credential {
                    part: source,
                    line: 3,
                })
            );
            let text = error.map(|e| e.to_string()).unwrap_or_default();
            assert!(text.contains('3') && !text.contains("hunter2"), "{text}");
        }
        let ask = || vec![(Role::User, vec![Part::new(Question, "hello")])];
        assert!(matches!(
            Outbound::check(secret.into(), ask()),
            Err(OutboundError::Credential { part: System, .. })
        ));
        assert!(Outbound::check("system".into(), ask()).is_ok());
    }

    #[test]
    fn test_should_check_redis_commands_only_in_text_of_a_person() {
        let check = |source| {
            let text = "GET a\nAUTH hunter2";
            Outbound::check(
                String::new(),
                vec![(Role::User, vec![Part::new(source, text)])],
            )
        };
        assert_eq!(
            check(PartSource::Sql).err(),
            Some(OutboundError::Credential {
                part: PartSource::Sql,
                line: 2,
            })
        );
        assert!(check(PartSource::Table("auth".into())).is_ok());
    }

    #[test]
    fn test_should_number_pictures_and_count_them() -> anyhow::Result<()> {
        let bytes = crate::ai::picture::testing::png(4, 3, "");
        let picture = |name: &str| anyhow::Ok(Arc::new(Picture::new(name.into(), &bytes)?));
        let (first, second) = (picture("a.png")?, picture("b.png")?);
        let ask = |count: usize| {
            let mut parts = vec![Part::picture(first.clone()); count];
            parts.push(Part::picture(second.clone()));
            parts.push(Part::new(PartSource::Question, "?").after("\n\n"));
            Outbound::check(String::new(), vec![(Role::User, parts)])
        };
        let sent = ask(1)?;
        assert_eq!(sent.contents(), ["附件 a.png", "附件 b.png", "问题"]);
        let text = sent.transcript();
        assert!(text.contains("图片 1：a.png，4 × 3") && text.contains("图片 2：b.png"));
        assert_eq!(sent.pictures().collect::<Vec<_>>(), [&first, &second]);
        assert_eq!(ask(12).err(), Some(OutboundError::TooLong));
        Ok(())
    }

    #[test]
    fn test_should_join_parts_and_limit_the_length() -> anyhow::Result<()> {
        let ask = |text: String| {
            let parts = vec![
                Part::new(PartSource::Instruction, "do"),
                Part::new(PartSource::Question, text).after("\n\n"),
            ];
            Outbound::check("ab".into(), vec![(Role::User, parts)])
        };
        let sent = ask("this".into())?;
        assert_eq!(
            sent.items(),
            [Item::User {
                text: "do\n\nthis".into(),
                pictures: Vec::new(),
            }]
        );
        assert!(!format!("{sent:?}").contains("this"));
        assert!(ask("好".repeat(MAX_CHARS - 6)).is_ok());
        assert_eq!(
            ask("好".repeat(MAX_CHARS - 5)).err(),
            Some(OutboundError::TooLong)
        );
        assert_eq!(
            Outbound::check("ab".into(), vec![(Role::User, vec![])]).err(),
            Some(OutboundError::Empty)
        );
        Ok(())
    }
}
