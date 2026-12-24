//! Load collection definitions, prepare narrowly scoped MongoDB commands,
//! and check a fresh definition immediately before applying a reviewed change.
use std::{sync::Arc, time::Duration};

use anyhow::bail;
use tokio::time::timeout;

use super::*;
use crate::i18n::{tf, tr};

mod indexes;
mod schema;
#[cfg(test)]
mod tests;

pub(crate) use indexes::{Index, IndexAction, IndexDraft};
pub(crate) use schema::{ACTIONS, LEVELS, pipeline_json, validation_preview, view_pipeline};

const MAX_DEFINITION: usize = 2 * 1024 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(25);
const WRITE_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone)]
pub(crate) struct Catalog {
    pub name: String,
    pub indexes: Vec<Index>,
    pub options: Document,
    pub view: bool,
    signature: Arc<[u8]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Effect {
    Index,
    Validator,
    View(String),
    DropView,
}

#[derive(Debug, Clone)]
pub(crate) struct Change {
    origin: String,
    signature: Arc<[u8]>,
    pub title: &'static str,
    pub command: String,
    pub effect: Effect,
    pub warning: Option<&'static str>,
}

impl Catalog {
    pub async fn load(db: &Source, name: &str, cancel: &CancellationToken) -> Result<Self> {
        collection(name)?;
        check_cancel(cancel)?;
        tokio::select! {
            () = cancel.cancelled() => bail!(tr("已取消读取集合定义")),
            result = timeout(READ_TIMEOUT,Self::read(database(db)?,name)) => result.context(tr("读取集合定义超时"))?,
        }
    }

    async fn read(handle: Database, name: &str) -> Result<Self> {
        let mut rows = handle
            .run_cursor_command(doc! {"listCollections":1,"filter":{"name":name},"nameOnly":false})
            .await
            .context(tr("无法读取集合与视图定义"))?;
        let info = rows
            .try_next()
            .await?
            .context(tr("集合或视图不存在，请刷新对象列表"))?;
        ensure!(
            info.get_str("name")? == name,
            tr("服务器返回的集合名不一致")
        );
        let view = info.get_str("type")? == "view";
        let options = info
            .get_document("options")
            .context(tr("缺少集合选项"))?
            .clone();
        let mut bytes = bson::to_vec(&info)?;
        ensure!(bytes.len() <= MAX_DEFINITION, tr("集合定义超过 2 MiB"));
        let mut indexes = vec![];
        if !view {
            let mut cursor = handle
                .run_cursor_command(doc! {"listIndexes":name})
                .await
                .context(tr("无法读取索引列表"))?;
            while let Some(spec) = cursor.try_next().await? {
                ensure!(indexes.len() < 128, tr("索引数量超出设计器上限"));
                let encoded = bson::to_vec(&spec)?;
                ensure!(
                    bytes.len().saturating_add(encoded.len()) <= MAX_DEFINITION,
                    tr("索引定义超过 2 MiB")
                );
                bytes.extend(encoded);
                indexes.push(Index::try_from(spec)?);
            }
        }
        Ok(Self {
            name: name.to_owned(),
            indexes,
            view,
            options,
            signature: bytes.into(),
        })
    }

    fn change(
        &self,
        title: &'static str,
        command: Document,
        effect: Effect,
        warning: Option<&'static str>,
    ) -> Result<Change> {
        ensure!(
            bson::to_vec(&command)?.len() <= MAX_DEFINITION,
            tr("请将定义限制在 2 MiB 以内")
        );
        let text = editor_json(&command)?;
        ensure!(
            bson::to_vec(&command)? == bson::to_vec(&parse_document(&text)?)?,
            tr("定义无法往返转换为扩展 JSON，请核对保留字段名")
        );
        Ok(Change {
            title,
            command: text,
            effect,
            warning,
            origin: self.name.clone(),
            signature: self.signature.clone(),
        })
    }
}

impl Change {
    pub async fn apply(
        &self,
        db: &Source,
        readonly: bool,
        cancel: &CancellationToken,
    ) -> Result<()> {
        ensure!(!readonly, tr("当前连接为只读"));
        let now = Catalog::load(db, &self.origin, cancel)
            .await
            .context(tr("提交前核对集合失败"))?;
        ensure!(
            now.signature == self.signature,
            tr("集合、索引或视图定义已改变，请重新读取后核对")
        );
        check_cancel(cancel)?;
        // Once sent, a DDL operation may finish even if the client disconnects.
        // Wait for acknowledgement and never silently replay the command.
        timeout(WRITE_TIMEOUT, db.rows(&self.command))
            .await
            .context(tr("等待服务器确认超时，操作可能已生效，请刷新后核对"))?
            .with_context(|| {
                tf!(
                    "{}失败，请刷新后核对",
                    "Failed: {}. Refresh and check",
                    self.title
                )
            })?;
        Ok(())
    }
}

fn parse_object(text: &str) -> Result<Document> {
    ensure!(
        text.len() <= MAX_DEFINITION,
        tr("请输入不超过 2 MiB 的 JSON 对象")
    );
    parse_document(text).context(tr("请输入有效的扩展 JSON 对象"))
}
