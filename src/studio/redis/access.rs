//! ACL changes are sent as separate bulk strings, never as a shell command.
//! Do not retain the password hashes returned by ACL GETUSER.
use std::{collections::BTreeMap, fmt};

use anyhow::anyhow;
use redis::{Cmd, from_redis_value};
use secrecy::{ExposeSecret, SecretString};
use zeroize::Zeroizing;

use super::*;
use crate::{
    i18n::tr,
    studio::access::accounts::{
        Account, Details, Directory, Operation, Realm, choose_name, valid_name,
    },
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rules {
    commands: String,
    keys: String,
    channels: String,
}
impl Rules {
    pub fn commands(&self) -> &str {
        &self.commands
    }
    pub fn keys(&self) -> &str {
        &self.keys
    }
    pub fn channels(&self) -> &str {
        &self.channels
    }

    pub fn parse(commands: &str, keys: &str, channels: &str) -> Result<Self> {
        let commands = rules(commands, |token| {
            token.strip_prefix(['+', '-']).is_some_and(|name| {
                let verb = name.strip_prefix('@').unwrap_or(name);
                !verb.is_empty()
                    && verb
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-|".contains(&b))
            })
        })
        .context(tr("命令规则须以 + 或 - 开头，如 +get 或 +@read"))?;
        ensure!(
            !commands.is_empty(),
            tr("至少输入一条命令规则。拒绝所有命令可填 -@all")
        );
        let keys = rules(keys, |token| {
            ["~", "%R~", "%W~", "%RW~"].iter().any(|prefix| {
                token
                    .strip_prefix(prefix)
                    .is_some_and(|pattern| !pattern.is_empty())
            })
        })
        .context(tr("键规则须以 ~、%R~、%W~ 或 %RW~ 开头"))?;
        let channels = rules(channels, |token| {
            token
                .strip_prefix('&')
                .is_some_and(|pattern| !pattern.is_empty())
        })
        .context(tr("频道规则须以 & 开头"))?;
        Ok(Self {
            commands,
            keys,
            channels,
        })
    }

    fn append_to(&self, c: &mut Cmd) {
        c.arg("-@all").arg("resetkeys").arg("resetchannels");
        for group in [&self.commands, &self.keys, &self.channels] {
            for token in group.split_ascii_whitespace() {
                c.arg(token);
            }
        }
    }
}

fn rules(text: &str, valid: impl Fn(&str) -> bool) -> Result<String> {
    ensure!(text.len() <= 8192, tr("一组 ACL 规则最多 8 KiB"));
    let parts = text.split_whitespace().collect::<Vec<_>>();
    ensure!(parts.len() <= 256, tr("一组最多 256 个规则"));
    for token in &parts {
        ensure!(
            token.len() <= 1024 && valid(token) && !token.chars().any(char::is_control),
            tr("规则无效或超过 1 KiB")
        );
    }
    Ok(parts.join(" "))
}

#[derive(Clone, PartialEq, Eq)]
struct Revision([u8; 32]);
impl fmt::Debug for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<revision>")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedisUser {
    pub active: bool,
    pub has_password: bool,
    pub rules: Rules,
    pub selectors: usize,
    legacy: bool,
    revision: Revision,
}

type Info = BTreeMap<String, Value>;

impl RedisUser {
    pub fn editable_rules(&self) -> bool {
        !self.legacy
            && self.selectors == 0
            && Rules::parse(&self.rules.commands, &self.rules.keys, &self.rules.channels).is_ok()
    }

    fn read(mut fields: Info) -> Result<Self> {
        let flags: Vec<String> =
            from_redis_value(fields.remove("flags").context(tr("缺少 ACL 状态"))?)?;
        let hashes: Vec<Vec<u8>> =
            from_redis_value(fields.remove("passwords").context(tr("无法读取凭据状态"))?)
                .map_err(|_| anyhow!(tr("Redis 凭据状态无效")))?;
        let mut digest = Sha256::new();
        for hash in &hashes {
            digest.update(hash);
        }
        let has_password = !hashes.is_empty() && !flags.iter().any(|f| f == "nopass");
        drop(Zeroizing::new(hashes));
        let active = flags.iter().any(|f| f == "on");
        let legacy =
            !fields.contains_key("channels") || matches!(fields.get("keys"), Some(Value::Array(_)));
        let selectors = match fields.get("selectors") {
            None => 0,
            Some(Value::Array(items)) => items.len(),
            Some(_) => bail!(tr("无法读取 ACL 选择器")),
        };
        let mut take = |key: &str| -> Result<String> {
            let text = match fields.remove(key) {
                Some(Value::Array(parts)) => {
                    let old: Vec<String> = from_redis_value(Value::Array(parts))?;
                    old.join(" ")
                }
                Some(part) => from_redis_value(part)?,
                None if key == "channels" => String::new(),
                None => bail!(tr("缺少 ACL 规则")),
            };
            ensure!(text.len() <= 64 * 1024, tr("ACL 规则过长"));
            Ok(text)
        };
        let rules = Rules {
            commands: take("commands")?,
            keys: take("keys")?,
            channels: take("channels")?,
        };
        Ok(Self {
            active,
            has_password,
            rules,
            selectors,
            legacy,
            revision: Revision(digest.finalize().into()),
        })
    }
}

pub(in crate::studio) async fn directory(db: &Source, target: Option<&str>) -> Result<Directory> {
    let driver = driver(db)?;
    let mut conn = driver.connection().await?;
    let (current, mut names): (String, Vec<String>) = pipe()
        .cmd("ACL")
        .arg("WHOAMI")
        .cmd("ACL")
        .arg("USERS")
        .query_async(&mut conn)
        .await
        .context(tr(
            "读取 Redis 用户失败，请检查 ACL WHOAMI 和 ACL USERS 权限"
        ))?;
    ensure!(names.len() <= 4096, tr("此实例的 ACL 用户超过 4,096 个"));
    for name in &names {
        valid_name(name)?;
    }
    names.sort_unstable();
    let selected = if let Some(name) = choose_name(&names, target) {
        let raw: Option<Info> = cmd("ACL")
            .arg("GETUSER")
            .arg(name)
            .query_async(&mut conn)
            .await
            .map_err(|_| anyhow!(tr("无法读取指定账户，请检查 ACL GETUSER 权限")))?;
        let person = RedisUser::read(raw.context(tr("用户已被删除，请刷新"))?)?;
        Some(Account {
            name: name.to_owned(),
            protected: name == current || name == "default",
            details: Details::Redis(person),
        })
    } else {
        None
    };
    let restriction = driver
        .is_cluster()
        .then(|| tr("集群 ACL 按节点管理。这里只读显示首个主节点，避免产生不一致的授权。").into());
    Ok(Directory {
        realm: Realm::Redis,
        names,
        selected,
        restriction,
    })
}

fn password(c: &mut Cmd, secret: &SecretString) {
    let mut argument = Zeroizing::new(String::from(">"));
    argument.push_str(secret.expose_secret());
    c.arg("resetpass").arg(argument.as_str());
}

pub(in crate::studio) async fn apply(db: &Source, name: &str, operation: &Operation) -> Result<()> {
    let server = driver(db)?;
    ensure!(
        !server.is_cluster() && name != "default",
        tr("此账户受保护或需要逐节点管理")
    );
    let mut conn = server.connection().await?;
    let mut request = cmd("ACL");
    if matches!(operation, Operation::Remove) {
        let n: i64 = request
            .arg("DELUSER")
            .arg(name)
            .query_async(&mut conn)
            .await
            .context(tr("删除 ACL 用户失败，请刷新后核对"))?;
        ensure!(n == 1, tr("用户不存在，未执行删除"));
        return Ok(());
    }
    request.arg("SETUSER").arg(name);
    match operation {
        Operation::CreateRedis {
            rules,
            password: secret,
        } => {
            request.arg("on");
            rules.append_to(&mut request);
            password(&mut request, secret);
        }
        Operation::RedisRules(rules) => rules.append_to(&mut request),
        Operation::Password(secret) => password(&mut request, secret),
        Operation::Active(active) => {
            request.arg(if *active { "on" } else { "off" });
        }
        _ => bail!(tr("不支持的 Redis 账户操作")),
    }
    request
        .query_async::<()>(&mut conn)
        .await
        .map_err(|_| anyhow!(tr("Redis 未确认该变更。请刷新并核对 ACL 权限、规则和版本")))
}
