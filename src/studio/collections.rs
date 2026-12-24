//! Local favorites and virtual folders scoped to the connected catalog.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::{Url, form_urlencoded::Serializer};

use super::library::{Library, Snapshot};
use crate::{config::connection::ConnectionConfig, db::value::hex_bytes, i18n::tr};

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct Book {
    pub stars: BTreeSet<String>,
    pub folders: BTreeMap<String, BTreeSet<String>>,
}
pub type Saved = Snapshot<Book>;

pub fn library(config: &ConnectionConfig) -> Result<Library> {
    Library::scoped("object-groups.json", config)
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Group {
    #[default]
    Starred,
    Folder(String),
}
impl Group {
    pub fn label(&self) -> &str {
        match self {
            Self::Starred => tr("已收藏"),
            Self::Folder(name) => name,
        }
    }
}

impl Book {
    pub fn groups(&self) -> Vec<Group> {
        std::iter::once(Group::Starred)
            .chain(self.folders.keys().cloned().map(Group::Folder))
            .collect()
    }
    pub fn members(&self, group: &Group) -> Option<&BTreeSet<String>> {
        match group {
            Group::Starred => Some(&self.stars),
            Group::Folder(name) => self.folders.get(name),
        }
    }
    pub fn toggle(&mut self, group: &Group, name: &str) -> Result<bool> {
        let names = match group {
            Group::Starred => &mut self.stars,
            Group::Folder(folder) => self.folders.get_mut(folder).context(tr("分组已被移除"))?,
        };
        if names.remove(name) {
            return Ok(false);
        }
        names.insert(name.to_string());
        Ok(true)
    }
    /// Preserve names that were missing from a partially loaded catalog.
    pub fn update(
        &mut self,
        previous: Option<&Group>,
        name: &str,
        visible: &[String],
        selection: Vec<String>,
    ) -> Result<Group> {
        let group = if previous == Some(&Group::Starred) {
            Group::Starred
        } else {
            let name = name.trim();
            ensure!(
                !name.is_empty()
                    && name.chars().count() <= 64
                    && !name.chars().any(char::is_control),
                tr("分组名需为 1 至 64 个可见字符")
            );
            ensure!(
                !matches!(name, "已收藏" | "全部对象"),
                tr("请使用其他分组名称")
            );
            Group::Folder(name.into())
        };
        let mut members = if let Some(previous) = previous {
            self.members(previous).context(tr("分组已被移除"))?.clone()
        } else {
            BTreeSet::new()
        };
        for item in visible {
            members.remove(item);
        }
        members.extend(selection);
        match &group {
            Group::Starred => self.stars = members,
            Group::Folder(key) => {
                ensure!(
                    previous == Some(&group) || !self.folders.contains_key(key),
                    tr("已存在同名分组")
                );
                if let Some(Group::Folder(old)) = previous {
                    self.folders.remove(old);
                }
                self.folders.insert(key.clone(), members);
            }
        }
        Ok(group)
    }
}

/// An object link never contains a DSN or a command. Only a local profile
/// that resolves to the same endpoint and catalog can satisfy the digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectLink {
    scope: String,
    pub name: String,
}
fn scope(config: &ConnectionConfig) -> Result<String> {
    let identity = (
        &config.id,
        &config.kind,
        &config.host,
        config.port,
        &config.sqlite_path,
        &config.database,
        config.catalog_namespace(),
        &config.username,
        config.is_demo,
    );
    let bytes = serde_json::to_vec(&identity).context(tr("无法识别链接所属的数据库"))?;
    Ok(hex_bytes(&Sha256::digest(&bytes)))
}

impl ObjectLink {
    pub const PREFIX: &'static str = "tabula://object/";
    pub fn new(config: &ConnectionConfig, name: &str) -> Result<Self> {
        ensure!(
            !name.is_empty() && name.len() <= 4096 && !name.chars().any(char::is_control),
            tr("对象名无效或过长")
        );
        Ok(Self {
            scope: scope(config)?,
            name: name.to_string(),
        })
    }
    pub fn matches(&self, config: &ConnectionConfig) -> bool {
        scope(config).is_ok_and(|digest| digest == self.scope)
    }
    pub fn uri(&self) -> String {
        let query = Serializer::new(String::new())
            .append_pair("name", &self.name)
            .finish();
        format!("{}{}?{query}", Self::PREFIX, self.scope)
    }
    pub fn parse(text: &str) -> Option<Self> {
        if !text.starts_with(Self::PREFIX) || text.len() > 16384 {
            return None;
        }
        let url = Url::parse(text).ok()?;
        let scope = url.path().strip_prefix('/')?;
        if scope.len() != 64 || !scope.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let (k, v) = url.query_pairs().next()?;
        if k != "name" || v.is_empty() || v.len() > 4096 || v.chars().any(char::is_control) {
            return None;
        }
        let link = Self {
            scope: scope.to_owned(),
            name: v.into_owned(),
        };
        (link.uri() == text).then_some(link)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_links_roundtrip_without_credentials_or_commands() -> Result<()> {
        let mut config = ConnectionConfig::from_uri("Demo", "postgres://someone@localhost/demo")?;
        let link = ObjectLink::new(&config, "订单 + /#?&<test>")?;
        let uri = link.uri();
        assert!(!uri.contains("localhost") && !uri.contains("someone"));
        assert_eq!(ObjectLink::parse(&uri), Some(link.clone()));
        for part in ["&sql=select+1", "#bad", "&name=other"] {
            assert!(ObjectLink::parse(&format!("{uri}{part}")).is_none());
        }
        config.name = "changed".into();
        assert!(link.matches(&config));
        config.schema = Some("billing".into());
        assert!(!link.matches(&config));
        Ok(())
    }
    #[test]
    fn multigroup_membership_and_partial_catalog_preserve_unseen_items() -> Result<()> {
        let mut book = Book::default();
        let names = vec!["products".into(), "sales".into()];
        let first = book.update(None, "销售", &names, names.clone())?;
        let second = book.update(None, "临时", &names, vec!["sales".into()])?;
        book.toggle(&Group::Starred, "sales")?;
        assert!(book.update(Some(&first), "临时", &names, vec![]).is_err());
        assert_eq!(book.members(&first).unwrap().len(), 2);
        let renamed = book.update(Some(&first), "本月", &names[..1], vec![])?;
        assert!(book.members(&first).is_none());
        assert!(book.members(&renamed).unwrap().contains("sales"));
        assert!(!book.toggle(&second, "sales")?);
        assert!(book.stars.contains("sales"));
        assert!(book.update(None, "已收藏", &names, vec![]).is_err());
        Ok(())
    }
}
