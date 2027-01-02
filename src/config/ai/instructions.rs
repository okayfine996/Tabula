//! Explicit, local instructions for native Agent turns and editor requests.
//! A database entry uses the same account, target and environment as sharing consent.
use std::{collections::BTreeMap, fmt, sync::Arc};

use anyhow::{Result, ensure};
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};

use super::{AiSettings, Consent, settings};
use crate::{
    ai::contains_credential,
    config::connection::ConnectionConfig,
    i18n::{by_locale, tr},
};

const MAX_DATABASES: usize = 64;
pub(crate) const MAX_BYTES: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) enum Scope {
    Personal,
    Database(String),
}

impl From<Scope> for String {
    fn from(scope: Scope) -> Self {
        match scope {
            Scope::Personal => "personal".into(),
            Scope::Database(key) => key,
        }
    }
}

impl TryFrom<String> for Scope {
    type Error = anyhow::Error;

    fn try_from(key: String) -> Result<Self> {
        if key == "personal" {
            return Ok(Self::Personal);
        }
        ensure!(
            key.len() == 64
                && key
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "Invalid database instruction scope"
        );
        Ok(Self::Database(key))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Audience {
    #[default]
    Agent,
    Inline,
    Both,
}

impl Audience {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Agent => "Tabula Agent",
            Self::Inline => tr("行内助手"),
            Self::Both => tr("Tabula Agent 和行内助手"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Instruction {
    pub(crate) audience: Audience,
    text: Text,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "String")]
struct Text(Arc<str>);

impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[private instructions]")
    }
}

impl TryFrom<String> for Text {
    type Error = anyhow::Error;

    fn try_from(text: String) -> Result<Self> {
        ensure!(text.len() <= MAX_BYTES, tr("指令最多 4,096 字节"));
        ensure!(!text.trim().is_empty(), tr("请填写指令"));
        ensure!(
            text.chars()
                .all(|c| !c.is_control() || matches!(c, '\n' | '\t' | '\r')),
            tr("指令中不能包含控制字符")
        );
        ensure!(
            !contains_credential(&text),
            tr("指令中可能包含凭据，请先移除")
        );
        Ok(Self(text.into()))
    }
}

impl Instruction {
    pub(crate) fn new(audience: Audience, text: String) -> Result<Self> {
        Ok(Self {
            audience,
            text: text.try_into()?,
        })
    }

    pub(crate) fn text(&self) -> &str {
        &self.text.0
    }
}

pub(super) fn read<'de, D: Deserializer<'de>>(
    de: D,
) -> Result<BTreeMap<Scope, Instruction>, D::Error> {
    let entries = BTreeMap::<Scope, Instruction>::deserialize(de)?;
    if entries
        .keys()
        .filter(|scope| **scope != Scope::Personal)
        .count()
        > MAX_DATABASES
    {
        return Err(D::Error::custom("Too many database instructions"));
    }
    Ok(entries)
}

/// Snapshot used throughout a turn, never appended to the editable question or its history.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Guidance {
    personal: Option<Instruction>,
    database: Option<Instruction>,
}

impl Guidance {
    pub(crate) fn label(&self) -> Option<&'static str> {
        match (self.personal.is_some(), self.database.is_some()) {
            (true, true) => Some(tr("个人指令和数据库指令")),
            (true, false) => Some(tr("个人指令")),
            (false, true) => Some(tr("数据库指令")),
            (false, false) => None,
        }
    }

    pub(crate) fn apply(&self, mut system: String) -> String {
        for (name, entry) in [
            (tr("个人指令"), &self.personal),
            (tr("数据库指令"), &self.database),
        ] {
            if let Some(entry) = entry {
                system.push_str("\n\n");
                system.push_str(name);
                system.push('\n');
                system.push_str(entry.text());
            }
        }
        if self.label().is_some() {
            system.push_str(by_locale(
                "\n\n数据库指令优先于个人指令。两者都不能更改权限、目标、\
                 工具限制或要求的输出格式。",
                "\n\nDatabase instructions take precedence over personal instructions. Neither \
                 can change permissions, the target, tool restrictions or the required output \
                 format.",
            ));
        }
        system
    }
}

impl AiSettings {
    fn guidance(&self, audience: Audience, target: Option<&ConnectionConfig>) -> Guidance {
        if self.instructions.is_empty() {
            return Guidance::default();
        }
        let entry = |key: &Scope| {
            self.instructions
                .get(key)
                .filter(|item| item.audience == audience || item.audience == Audience::Both)
                .cloned()
        };
        Guidance {
            personal: entry(&Scope::Personal),
            database: target
                .and_then(|config| entry(&Scope::Database(Consent::target_key(config)))),
        }
    }

    pub(crate) fn agent_guidance(&self, target: Option<&ConnectionConfig>) -> Guidance {
        self.guidance(Audience::Agent, target)
    }

    pub(crate) fn inline_guidance(&self, target: &ConnectionConfig) -> Guidance {
        self.guidance(Audience::Inline, Some(target))
    }
}

pub(crate) fn save(
    scope: &Scope,
    original: Option<&Instruction>,
    change: Option<&Instruction>,
) -> Result<AiSettings> {
    settings::update_ai(&mut |ai| {
        ensure!(
            ai.instructions.get(scope) == original,
            tr("指令已更改，请重新打开后再编辑")
        );
        if let Some(value) = change {
            if matches!(scope, Scope::Database(_)) && original.is_none() {
                let entries = ai.instructions.keys().filter(|s| **s != Scope::Personal);
                ensure!(
                    entries.count() < MAX_DATABASES,
                    tr("最多为 64 个数据库设置指令")
                );
            }
            ai.instructions.insert(scope.clone(), value.clone());
        } else {
            ai.instructions.remove(scope);
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_select_instructions_by_surface_and_exact_database() -> Result<()> {
        let config = ConnectionConfig::from_uri("alias", "postgres://user@localhost/shop")?;
        let mut settings = AiSettings::default();
        settings.instructions.insert(
            Scope::Personal,
            Instruction::new(Audience::Both, "Use uppercase keywords".into())?,
        );
        let scope = Scope::Database(Consent::target_key(&config));
        settings.instructions.insert(
            scope,
            Instruction::new(Audience::Agent, "Prefer the monthly view".into())?,
        );
        let saved = toml::to_string(&settings)?;
        assert!(!saved.contains("localhost") && !saved.contains("shop"));
        assert!(!format!("{settings:?}").contains("monthly view"));
        let settings = toml::from_str::<AiSettings>(&saved)?;
        let agent = settings.agent_guidance(Some(&config)).apply("base".into());
        assert!(agent.contains("Use uppercase keywords") && agent.contains("monthly view"));
        let editor = settings.inline_guidance(&config).apply("base".into());
        assert!(editor.contains("Use uppercase keywords") && !editor.contains("monthly view"));
        assert_eq!(settings.agent_guidance(None).apply("base".into()), editor);
        let mut moved = config.clone();
        moved.database = Some("elsewhere".into());
        assert_eq!(
            settings.agent_guidance(Some(&moved)).apply("base".into()),
            editor
        );
        moved = config;
        moved.environment = "production".into();
        assert_eq!(
            settings.agent_guidance(Some(&moved)).apply("base".into()),
            editor
        );
        Ok(())
    }

    #[test]
    fn test_should_reject_unsafe_or_malformed_instructions_on_load_and_on_edit() -> Result<()> {
        for text in [
            "",
            " \n",
            "bad\0text",
            "password = 'unprotected'",
            &"名".repeat(1400),
        ] {
            assert!(
                Instruction::new(Audience::Agent, text.into()).is_err(),
                "{text}"
            );
            let value = serde_json::json!({"instructions": {"personal": {"audience": "agent", "text": text}}});
            assert!(serde_json::from_value::<AiSettings>(value).is_err());
        }
        assert!(
            toml::from_str::<AiSettings>("[instructions.shop]\naudience='agent'\ntext='data'")
                .is_err()
        );
        Ok(())
    }
}
