//! Version-specific GridFS browsing. Every operation keeps the bucket and
//! BSON id together. Filenames are display data, never local paths or ids.
use std::{future::IntoFuture, str::FromStr, time::Duration};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Local};
use futures_util::TryStreamExt;
use mongodb::{
    Collection,
    bson::{Bson, Document, doc},
    gridfs::FilesCollectionDocument,
};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{collection, database};
use crate::{
    i18n::{tf, tr},
    local_file::MIB,
    studio::{Source, check_cancel},
};

mod transfer;
pub(crate) use transfer::Upload;
#[cfg(test)]
mod tests;

pub(crate) const PAGE: usize = 30;
const MAX_OFFSET: usize = 1_000_000;
const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_BYTES: u64 = 2048 * MIB;

async fn timed<T, E>(op: impl IntoFuture<Output = Result<T, E>>) -> Result<T>
where
    E: Into<anyhow::Error>,
{
    timeout(TIMEOUT, op.into_future())
        .await
        .context(tr("GridFS 操作超时，请刷新后核对状态"))?
        .map_err(Into::into)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Bucket(String);

impl TryFrom<&str> for Bucket {
    type Error = anyhow::Error;

    fn try_from(name: &str) -> Result<Self> {
        name.parse()
    }
}

impl FromStr for Bucket {
    type Err = anyhow::Error;

    fn from_str(name: &str) -> Result<Self> {
        ensure!(
            (1..=120).contains(&name.len())
                && name.trim() == name
                && name.split('.').all(|p| !p.is_empty()
                    && p.chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ' '))),
            tr("存储桶名称需要 1 至 120 字节，支持文字、数字、空格、点、连字符和下划线")
        );
        collection(&format!("{name}.files"))?;
        Ok(Self(name.to_owned()))
    }
}

impl Bucket {
    pub(crate) fn name(&self) -> &str {
        &self.0
    }
    fn files(&self, db: &Source) -> Result<Collection<Document>> {
        Ok(database(db)?.collection(&format!("{}.files", self.0)))
    }
    fn chunks(&self, db: &Source) -> Result<Collection<Document>> {
        Ok(database(db)?.collection(&format!("{}.chunks", self.0)))
    }

    pub(crate) async fn list(
        &self,
        db: &Source,
        query: &str,
        offset: usize,
        cancel: &CancellationToken,
    ) -> Result<List> {
        check_cancel(cancel)?;
        ensure!(
            query.len() <= 256 && !query.chars().any(char::is_control),
            tr("文件名筛选最多 256 字节，不能含有控制字符")
        );
        ensure!(offset <= MAX_OFFSET, tr("请缩小文件筛选范围"));
        let filter = if query.is_empty() {
            doc! {}
        } else {
            doc! {"filename":{"$regex":regex::escape(query),"$options":"i"}}
        };
        let mut cursor=timed(self.files(db)?.clone_with_type::<FilesCollectionDocument>()
            .find(filter)
            .projection(doc!{"filename":1,"length":1,"chunkSize":1,"uploadDate":1,"metadata.tabulaSha256":1})
            .sort(doc!{"uploadDate":-1,"_id":-1})
            .skip(offset as u64).limit(PAGE as i64 + 1).batch_size(PAGE as u32+1)
            .max_time(TIMEOUT)).await.context(tr("无法列出 GridFS 文件"))?;
        let mut items = Vec::with_capacity(PAGE);
        while let Some(file) = timed(cursor.try_next()).await? {
            check_cancel(cancel)?;
            if items.len() == PAGE {
                return Ok(List { items, more: true });
            }
            items.push(Version::from_file(self.clone(), file)?);
        }
        Ok(List { items, more: false })
    }
}

#[derive(Debug)]
pub(crate) struct List {
    pub(crate) items: Vec<Version>,
    pub(crate) more: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Version {
    bucket: Bucket,
    file: FilesCollectionDocument,
}

fn remote_name(name: &str) -> Result<()> {
    ensure!(
        (1..=1024).contains(&name.len())
            && !name.trim().is_empty()
            && !name.chars().any(char::is_control),
        tr("文件名需要 1 至 1024 字节，不能含有控制字符")
    );
    Ok(())
}

impl Version {
    fn from_file(bucket: Bucket, file: FilesCollectionDocument) -> Result<Self> {
        let scalar = match &file.id {
            Bson::Int32(_) | Bson::Int64(_) | Bson::ObjectId(_) => true,
            Bson::String(s) => s.len() <= 256 && !s.chars().any(char::is_control),
            Bson::Binary(v) => v.bytes.len() <= 128,
            _ => false,
        };
        ensure!(
            scalar,
            tr("文件版本标识需要 ObjectId、整数、短文本或短二进制值")
        );
        ensure!(
            file.chunk_size_bytes > 0 && file.chunk_size_bytes <= 16 * MIB as u32,
            tr("GridFS 分块大小无效")
        );
        ensure!(
            file.filename
                .as_ref()
                .is_none_or(|name| name.len() <= 4096 && !name.chars().any(char::is_control)),
            tr("存储桶中存在过长或无效的文件名")
        );
        ensure!(file.length <= i64::MAX as u64, tr("文件长度无效"));
        let version = Self { bucket, file };
        ensure!(
            version
                .file
                .metadata
                .as_ref()
                .is_none_or(|m| !m.contains_key("tabulaSha256"))
                || version.sha256().is_some(),
            tr("文件的 SHA-256 校验标记无效")
        );
        Ok(version)
    }

    pub(crate) fn name(&self) -> &str {
        self.file
            .filename
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(tr("未命名文件"))
    }
    pub(crate) fn suggested_name(&self) -> &str {
        let name = self.name();
        if name.len() <= 220
            && !name.starts_with('.')
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | ' ' | '(' | ')'))
        {
            name
        } else {
            "gridfs.bin"
        }
    }
    pub(crate) fn id(&self) -> String {
        match &self.file.id {
            Bson::ObjectId(id) => id.to_hex(),
            id => id.to_string(),
        }
    }
    pub(crate) fn size(&self) -> u64 {
        self.file.length
    }
    pub(crate) fn chunks(&self) -> u64 {
        self.size().div_ceil(u64::from(self.file.chunk_size_bytes))
    }
    pub(crate) fn date(&self) -> String {
        DateTime::from_timestamp_millis(self.file.upload_date.timestamp_millis()).map_or_else(
            || "—".to_owned(),
            |t| {
                t.with_timezone(&Local)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            },
        )
    }
    pub(crate) fn sha256(&self) -> Option<&str> {
        self.file
            .metadata
            .as_ref()?
            .get_str("tabulaSha256")
            .ok()
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    }

    // Preserve metadata written by other tools. A changed name, timestamp,
    // size or digest invalidates an outstanding confirmation.
    fn guard(&self) -> Document {
        let mut guard = doc! {
            "_id":{"$eq":&self.file.id}, "length": self.file.length as i64,
            "chunkSize":i64::from(self.file.chunk_size_bytes),"uploadDate":self.file.upload_date,
        };
        guard.insert(
            "filename",
            match &self.file.filename {
                Some(name) => doc! {"$eq":name},
                None => doc! {"$exists":false},
            },
        );
        if let Some(hash) = self.sha256() {
            guard.insert("metadata.tabulaSha256", hash);
        }
        guard
    }

    async fn verify(&self, db: &Source) -> Result<()> {
        let row = timed(
            self.bucket
                .files(db)?
                .find_one(self.guard())
                .projection(doc! {"_id":1}),
        )
        .await?;
        ensure!(row.is_some(), tr("文件已被更改或删除，请刷新文件列表"));
        Ok(())
    }

    pub(crate) async fn rename(&self, db: &Source, name: &str, readonly: bool) -> Result<()> {
        ensure!(!readonly, tr("只读连接不能重命名文件"));
        remote_name(name)?;
        ensure!(
            self.file.filename.as_deref() != Some(name),
            tr("请输入不同的文件名")
        );
        let outcome = timed(
            self.bucket
                .files(db)?
                .update_one(self.guard(), doc! {"$set":{"filename":name}}),
        )
        .await?;
        ensure!(
            outcome.matched_count == 1,
            tr("文件已被更改或删除，请刷新文件列表")
        );
        Ok(())
    }

    pub(crate) async fn delete(&self, db: &Source, readonly: bool) -> Result<()> {
        ensure!(!readonly, tr("只读连接不能删除文件"));
        let files = self.bucket.files(db)?;
        let chunks = self.bucket.chunks(db)?;
        let result = timed(files.delete_one(self.guard())).await?;
        ensure!(
            result.deleted_count == 1,
            tr("文件已被更改或删除，未删除分块，请刷新文件列表")
        );
        // Follow GridFS deletion order. Never remove chunks after a stale match.
        let deleted = timed(chunks.delete_many(doc! {"files_id":{"$eq":&self.file.id}}))
            .await
            .with_context(|| {
                tf!(
                    "文件记录已删除，清理分块失败，请核对版本 {}",
                    "The file record was deleted, but its chunks could not be. Check version {}",
                    self.id()
                )
            })?;
        ensure!(
            deleted.deleted_count == self.chunks(),
            tf!(
                "文件记录已删除，分块原本不完整，实际移除 {} 块",
                "The file record was deleted. The chunks were already incomplete, {} were removed",
                deleted.deleted_count
            )
        );
        Ok(())
    }
}
