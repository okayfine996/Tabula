//! Bounded local input and atomic output for synchronous codecs, the initial
//! workspace load and the final close callback. Long-running users call these
//! functions from a blocking worker. Database TLS files use Tokio directly.

use std::{
    fs,
    io::{Read, Write},
    path::Path,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use tempfile::Builder;
use tokio::{fs::File, io::AsyncReadExt, task::spawn_blocking, time::timeout};
use zeroize::Zeroizing;

use crate::i18n::{tf, tr};

pub(crate) const MIB: u64 = 1024 * 1024;
const MAX_PEM: u64 = 4 * MIB;
const IO_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) fn validate_input(path: &Path, limit: u64) -> Result<()> {
    let info = path.metadata().context(tr("无法查看所选文件"))?;
    ensure!(info.is_file(), tr("请选择普通文件"));
    ensure!(
        info.len() <= limit,
        tf!(
            "文件超过 {limit} 字节的读取上限",
            "The file exceeds the read limit of {limit} bytes"
        )
    );
    Ok(())
}

#[expect(
    clippy::disallowed_types,
    reason = "Synchronous decoder and startup callbacks use std::io::Read on the blocking thread"
)]
pub(crate) fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>> {
    validate_input(path, limit)?;
    let file = fs::File::open(path).context(tr("无法打开所选文件"))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= limit,
        tr("文件类型或大小已改变")
    );
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len())?);
    // Bound the actual stream even if another process appends after metadata().
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    ensure!(
        u64::try_from(bytes.len())? <= limit,
        tf!(
            "文件超过 {limit} 字节的读取上限",
            "The file exceeds the read limit of {limit} bytes"
        )
    );
    Ok(bytes)
}

#[expect(
    clippy::disallowed_types,
    reason = "The preview reads only a prefix from a local file on a blocking worker"
)]
pub(crate) fn read_prefix(path: &Path, limit: u64) -> Result<Vec<u8>> {
    validate_input(path, 256 * MIB)?;
    let file = fs::File::open(path).context(tr("无法打开所选文件"))?;
    ensure!(file.metadata()?.is_file(), tr("请选择普通文件"));
    let mut data = Vec::new();
    file.take(limit).read_to_end(&mut data)?;
    Ok(data)
}

pub(crate) fn read_text(path: &Path, limit: u64) -> Result<String> {
    String::from_utf8(read_limited(path, limit)?).context(tr("文件不是有效的 UTF-8 文本"))
}

#[expect(
    clippy::disallowed_methods,
    reason = "Synchronous configuration commits must also work before runtime startup and during \
              the final close callback"
)]
pub(crate) fn ensure_folder(path: &Path) -> Result<()> {
    fs::create_dir_all(path).context(tr("无法创建本地数据目录"))
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    ensure!(path.file_name().is_some(), tr("无效的目标文件名"));
    ensure_folder(parent)?;
    if path.try_exists()? {
        ensure!(
            path.symlink_metadata()?.is_file(),
            tr("请选择普通文件作为保存目标")
        );
    }
    // Keep the staging file private and on the same volume. A failed commit
    // leaves the original in place and removes only our own staging file.
    let mut file = Builder::new().prefix(".tabula-").tempfile_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)
        .context(tr("无法提交文件，原有内容未被替换"))?;
    Ok(())
}

pub(crate) fn write_limited(path: &Path, bytes: &[u8], limit: u64) -> Result<()> {
    ensure!(
        u64::try_from(bytes.len())? <= limit,
        tf!(
            "内容超过 {limit} 字节，已保留原文件",
            "The content exceeds {limit} bytes. The original file was kept"
        )
    );
    write_atomic(path, bytes)
}

pub(crate) async fn read_pem(path: &str) -> Result<Zeroizing<Vec<u8>>> {
    timeout(IO_TIMEOUT, async {
        let path = Path::new(path);
        let meta = tokio::fs::metadata(path).await?;
        ensure!(
            meta.is_file() && (1..=MAX_PEM).contains(&meta.len()),
            tr("证书或密钥需要为 4 MiB 以内的普通文件")
        );
        let file = File::open(path).await?;
        let mut data = Zeroizing::new(Vec::with_capacity(usize::try_from(meta.len())?));
        file.take(MAX_PEM + 1).read_to_end(&mut data).await?;
        ensure!(
            !data.is_empty() && u64::try_from(data.len())? <= MAX_PEM,
            tr("证书或密钥内容为空或过大")
        );
        Ok(data)
    })
    .await
    .context(tr("读取证书或密钥超时"))?
}

/// Non-blocking cross-process exclusion on a lock file next to the data.
/// Keeping the handle alive reserves the lease across atomic replacements.
#[derive(Debug)]
#[expect(
    clippy::disallowed_types,
    reason = "std::fs::File::try_lock provides the synchronous, cross-process OS lease"
)]
pub(crate) struct FileLease(fs::File);

impl FileLease {
    #[expect(
        clippy::disallowed_types,
        reason = "A non-waiting OS file lock is required before acknowledging job activation or \
                  writing local state"
    )]
    pub(crate) fn acquire(path: &Path) -> Result<Self> {
        let dir = path.parent().context(tr("找不到锁文件目录"))?;
        ensure_folder(dir)?;
        if path.try_exists()? {
            ensure!(path.symlink_metadata()?.is_file(), tr("请检查锁文件路径"));
        }
        let file = fs::File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        file.try_lock().context(tr("另一窗口正在使用此文件"))?;
        Ok(Self(file))
    }
}
impl Drop for FileLease {
    fn drop(&mut self) {
        if self.0.unlock().is_err() {
            tracing::warn!("释放本地锁失败，正在关闭文件");
        }
    }
}

/// Persist one job artifact without doing synchronous disk I/O on Tokio.
pub(crate) async fn publish(
    path: std::path::PathBuf,
    bytes: impl AsRef<[u8]> + Send + 'static,
) -> Result<()> {
    timeout(
        IO_TIMEOUT,
        spawn_blocking(move || write_atomic(&path, bytes.as_ref())),
    )
    .await
    .context(tr("写入任务文件超时"))?
    .context(tr("写入任务文件中断"))?
}

#[cfg(test)]
pub(crate) async fn test_file_count(path: &Path) -> Result<usize> {
    let mut dir = tokio::fs::read_dir(path).await?;
    let mut count = 0usize;
    while dir.next_entry().await?.is_some() {
        count = count.saturating_add(1);
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use tempfile::tempdir;

    use super::{MAX_PEM, read_limited, read_pem, read_text, write_atomic, write_limited};

    #[test]
    fn test_should_preserve_files_on_limit_errors_and_isolate_temp_names() -> Result<()> {
        let dir = tempdir()?;
        let file = dir.path().join("设置/settings.toml");
        let other = file.with_extension("toml.tmp");
        write_atomic(&other, b"another process")?;
        write_limited(&file, "测试".as_bytes(), 6)?;
        assert!(write_limited(&file, b"oversize", 6).is_err());
        assert!(read_limited(&file, 5).is_err());
        assert_eq!(read_text(&file, 6)?, "测试");
        assert!(write_atomic(dir.path(), b"invalid target").is_err());
        write_limited(&file, b"new", 6)?;
        assert_eq!(read_text(&file, 6)?, "new");
        assert_eq!(read_text(&other, 16)?, "another process");
        Ok(())
    }

    #[tokio::test]
    async fn test_should_reject_empty_or_oversized_identity_before_decoding() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("test.pem");
        let name = path.to_string_lossy();
        let file = tokio::fs::File::create(&path).await?;
        assert!(read_pem(&name).await.is_err());
        file.set_len(MAX_PEM + 1).await?;
        assert!(read_pem(&name).await.is_err());
        drop(file);
        tokio::fs::write(&path, b"test").await?;
        assert_eq!(read_pem(&name).await?.as_slice(), b"test");
        Ok(())
    }
}
