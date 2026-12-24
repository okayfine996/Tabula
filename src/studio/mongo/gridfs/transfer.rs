//! Uploads commit on close, after verifying that the local selection did not
//! change. Downloads validate each chunk before atomically replacing the target.
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use futures_util::{AsyncWriteExt as _, TryStreamExt};
use mongodb::{bson::doc, gridfs::GridFsUploadStream, options::GridFsBucketOptions};
use sha2::{Digest, Sha256};
use tempfile::Builder;
use tokio::{
    fs::{self, File},
    io::{AsyncReadExt, AsyncWriteExt as _},
    task::spawn_blocking,
};
use tokio_util::sync::CancellationToken;

use super::{Bucket, MAX_BYTES, TIMEOUT, Version, remote_name, timed};
use crate::{
    db::value::hex_bytes,
    i18n::{tf, tr},
    studio::{Source, check_cancel, mongo::database},
};

const BLOCK: usize = 256 * 1024;
const MAX_CHUNKS: u64 = 1_000_000;

#[derive(Clone, Debug)]
pub(crate) struct Upload {
    path: PathBuf,
    pub(crate) name: String,
    pub(crate) size: u64,
    pub(crate) sha256: String,
}

async fn input(path: &Path) -> Result<File> {
    let info = timed(fs::symlink_metadata(path)).await?;
    ensure!(
        info.is_file() && info.len() <= MAX_BYTES,
        tr("请选择不超过 2 GiB 的普通文件")
    );
    let file = timed(File::open(path)).await?;
    let info = timed(file.metadata()).await?;
    ensure!(
        info.is_file() && info.len() <= MAX_BYTES,
        tr("源文件类型或长度已变化")
    );
    Ok(file)
}

async fn send(
    file: &mut File,
    mut upload: Option<&mut GridFsUploadStream>,
    cancel: &CancellationToken,
) -> Result<(u64, String)> {
    let mut buf = vec![0u8; BLOCK];
    let mut digest = Sha256::new();
    let mut total = 0u64;
    loop {
        check_cancel(cancel)?;
        let read = timed(file.read(&mut buf)).await?;
        if read == 0 {
            break;
        }
        total = total.checked_add(read as u64).context(tr("文件过大"))?;
        ensure!(total <= MAX_BYTES, tr("文件已超过 2 GiB"));
        let bytes = buf.get(..read).context(tr("无法读取文件块"))?;
        digest.update(bytes);
        if let Some(stream) = upload.as_mut() {
            timed(stream.write_all(bytes))
                .await
                .context(tr("写入 GridFS 分块失败"))?;
        }
    }
    check_cancel(cancel)?;
    Ok((total, hex_bytes(&digest.finalize())))
}

impl Upload {
    pub(crate) async fn inspect(path: PathBuf, cancel: &CancellationToken) -> Result<Self> {
        check_cancel(cancel)?;
        let name = path
            .file_name()
            .and_then(|v| v.to_str())
            .context(tr("无法读取本地文件名称"))?
            .to_owned();
        remote_name(&name)?;
        let mut file = input(&path).await?;
        let (size, sha256) = send(&mut file, None, cancel).await?;
        Ok(Self {
            path,
            name,
            size,
            sha256,
        })
    }

    pub(crate) async fn save(
        &self,
        db: &Source,
        bucket: &Bucket,
        name: &str,
        readonly: bool,
        cancel: &CancellationToken,
    ) -> Result<String> {
        ensure!(!readonly, tr("只读连接不能上传文件"));
        check_cancel(cancel)?;
        remote_name(name)?;
        let mut file = input(&self.path).await?;
        ensure!(
            timed(file.metadata()).await?.len() == self.size,
            tr("源文件已变化，请重新选择")
        );
        let options = GridFsBucketOptions::builder()
            .bucket_name(bucket.name().to_owned())
            .build();
        let store = database(db)?.gridfs_bucket(options);
        let mut upload = timed(
            store
                .open_upload_stream(name)
                .metadata(doc! {"tabulaSha256":&self.sha256}),
        )
        .await?;
        let id = upload
            .id()
            .as_object_id()
            .context(tr("未得到 GridFS 版本号"))?
            .to_hex();
        let sent = send(&mut file, Some(&mut upload), cancel)
            .await
            .and_then(|(size, digest)| {
                ensure!(
                    size == self.size && digest == self.sha256,
                    tr("源文件内容已变化，请重新选择")
                );
                check_cancel(cancel)
            });
        if let Err(error) = sent {
            if let Err(cleanup) = timed(upload.abort()).await {
                return Err(error.context(tf!(
                    "上传未完成，清理分块失败，请核对版本 {id} · {cleanup}",
                    "The upload did not finish and its chunks could not be cleaned up. Check \
                     version {id} · {cleanup}"
                )));
            }
            return Err(error);
        }
        timed(upload.close()).await.with_context(|| {
            tf!(
                "上传提交未确认，请刷新查找版本 {id}",
                "The upload was not confirmed. Refresh and look for version {id}"
            )
        })?;
        Ok(id)
    }
}

impl Version {
    pub(crate) async fn download(
        &self,
        db: &Source,
        path: PathBuf,
        cancel: &CancellationToken,
    ) -> Result<u64> {
        check_cancel(cancel)?;
        ensure!(
            self.size() <= MAX_BYTES && self.chunks() <= MAX_CHUNKS,
            tr("下载上限为 2 GiB 或 100 万分块")
        );
        self.verify(db).await?;
        ensure!(path.file_name().is_some(), tr("请选择目标文件"));
        if timed(fs::try_exists(&path)).await? {
            ensure!(
                timed(fs::symlink_metadata(&path)).await?.is_file(),
                tr("请选择普通文件作为目标")
            );
        }
        let parent = path.parent().context(tr("请选择目标目录"))?.to_owned();
        let (file, temp) = timed(spawn_blocking(move || {
            Builder::new().prefix(".tabula-gridfs-").tempfile_in(parent)
        }))
        .await??
        .into_parts();
        let mut file = File::from_std(file);
        let digest = self.read_chunks(db, &mut file, cancel).await?;
        if let Some(expected) = self.sha256() {
            ensure!(
                expected.eq_ignore_ascii_case(&digest),
                tr("GridFS 内容校验失败，未替换目标文件")
            );
        }
        timed(file.flush()).await?;
        timed(file.sync_all()).await?;
        drop(file);
        self.verify(db).await?;
        check_cancel(cancel)?;
        timed(spawn_blocking(move || temp.persist(path))).await??;
        Ok(self.size())
    }

    // Read the GridFS collection in index order. Check n, subtype, exact
    // length and any surplus chunks, including for a declared zero-byte file.
    async fn read_chunks(
        &self,
        db: &Source,
        file: &mut File,
        cancel: &CancellationToken,
    ) -> Result<String> {
        let mut chunks = timed(
            self.bucket
                .chunks(db)?
                .find(doc! {"files_id":{"$eq":&self.file.id}})
                .projection(doc! {"n":1,"data":1,"_id":0})
                .sort(doc! {"n":1})
                .batch_size(4)
                .max_time(TIMEOUT),
        )
        .await?;
        let mut total = 0u64;
        let mut index = 0u64;
        let mut digest = Sha256::new();
        while let Some(chunk) = timed(chunks.try_next()).await? {
            check_cancel(cancel)?;
            let n = chunk.get_i32("n").context(tr("分块序号无效"))?;
            ensure!(
                index < self.chunks() && i64::from(n) == index as i64,
                tr("GridFS 缺少分块或出现重复序号")
            );
            let bytes = chunk
                .get_binary_generic("data")
                .context(tr("GridFS 分块不是二进制数据"))?;
            let expected = self
                .size()
                .saturating_sub(total)
                .min(u64::from(self.file.chunk_size_bytes));
            ensure!(
                bytes.len() as u64 == expected,
                tf!(
                    "GridFS 第 {index} 块长度不符",
                    "GridFS chunk {index} has the wrong length"
                )
            );
            digest.update(bytes);
            timed(file.write_all(bytes)).await?;
            total = total.saturating_add(expected);
            index = index.saturating_add(1);
        }
        ensure!(
            total == self.size() && index == self.chunks(),
            tr("GridFS 分块不完整，未替换目标文件")
        );
        Ok(hex_bytes(&digest.finalize()))
    }
}
