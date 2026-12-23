//! Key-level backup. Redis' DUMP encoding preserves binary values, streams
//! and sorted-set scores. Each record stores the server expiration time.
use std::{
    fs::File,
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
};

use anyhow::Context;

use super::*;
use crate::i18n::{tf, tr};

const MAGIC: &[u8] = b"TABULA-REDIS\x01";
const MAX_KEY: usize = 1024 * 1024;
const MAX_DUMP: usize = 256 * 1024 * 1024;
const MAX_KEYS: usize = 1_000_000;

#[derive(Debug)]
pub struct Report {
    pub keys: usize,
    pub bytes: u64,
    pub expiring: usize,
    pub skipped: usize,
}

fn append(w: &mut impl Write, hash: &mut Sha256, bytes: &[u8]) -> Result<()> {
    w.write_all(bytes)?;
    hash.update(bytes);
    Ok(())
}
pub async fn backup(
    db: &Source,
    pattern: &str,
    path: &Path,
    cancel: &CancellationToken,
) -> Result<Report> {
    let nodes = driver(db)?.primaries().await?;
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().context(tr("备份目录不可用"))?)?;
    let mut out = BufWriter::new(&mut temp);
    let mut hash = Sha256::new();
    append(&mut out, &mut hash, MAGIC)?;
    let mut report = Report {
        keys: 0,
        bytes: 0,
        expiring: 0,
        skipped: 0,
    };
    let mut seen = BTreeSet::new();
    for node in &nodes.nodes {
        let mut conn = node.connection.clone();
        let mut cursor = 0u64;
        loop {
            check_cancel(cancel)?;
            let (next, keys): (u64, Vec<Vec<u8>>) = cmd("SCAN")
                .arg(cursor)
                .arg("MATCH")
                .arg(if pattern.is_empty() { "*" } else { pattern })
                .arg("COUNT")
                .arg(200)
                .query_async(&mut conn)
                .await?;
            cursor = next;
            for key in keys {
                check_cancel(cancel)?;
                ensure!(key.len() <= MAX_KEY, tr("键名超过 1 MiB"));
                if !seen.insert(<[u8; 32]>::from(Sha256::digest(&key))) {
                    continue;
                }
                ensure!(
                    seen.len() <= MAX_KEYS,
                    tr("单次备份上限为 100 万个键，请缩小 MATCH 范围")
                );
                let (data, ttl, now): (Option<Vec<u8>>, i64, (i64, i64)) = pipe()
                    .atomic()
                    .cmd("DUMP")
                    .arg(&key)
                    .cmd("PTTL")
                    .arg(&key)
                    .cmd("TIME")
                    .query_async(&mut conn)
                    .await?;
                let Some(data) = data.filter(|_| ttl != 0 && ttl >= -1) else {
                    report.skipped += 1;
                    continue;
                };
                ensure!(data.len() <= MAX_DUMP, tr("单个键的 DUMP 大于 256 MiB"));
                let expires = if ttl > 0 {
                    report.expiring += 1;
                    timestamp(now)?
                        .checked_add(ttl)
                        .context(tr("过期时间超出范围"))?
                } else {
                    0
                };
                append(&mut out, &mut hash, &(key.len() as u32).to_le_bytes())?;
                append(&mut out, &mut hash, &(data.len() as u32).to_le_bytes())?;
                append(&mut out, &mut hash, &expires.to_le_bytes())?;
                append(&mut out, &mut hash, &key)?;
                append(&mut out, &mut hash, &data)?;
                report.keys += 1;
            }
            if cursor == 0 {
                break;
            }
        }
    }
    ensure!(report.keys > 0, tr("没有匹配的键，未写入文件"));
    append(&mut out, &mut hash, &u32::MAX.to_le_bytes())?;
    append(&mut out, &mut hash, &(report.keys as u64).to_le_bytes())?;
    out.write_all(&hash.finalize())?;
    out.flush()?;
    drop(out);
    check_cancel(cancel)?;
    temp.as_file().sync_all()?;
    report.bytes = temp.as_file().metadata()?.len();
    temp.persist(path)?;
    Ok(report)
}

struct Record {
    name: Vec<u8>,
    expires: i64,
    data: Vec<u8>,
}
fn fixed<const N: usize>(r: &mut impl Read) -> Result<[u8; N]> {
    let mut data = [0; N];
    r.read_exact(&mut data).context(tr("备份被截断"))?;
    Ok(data)
}

fn record(r: &mut impl Read) -> Result<Option<Record>> {
    let key = u32::from_le_bytes(fixed(r)?);
    if key == u32::MAX {
        return Ok(None);
    }
    let bytes = u32::from_le_bytes(fixed(r)?) as usize;
    let expires = i64::from_le_bytes(fixed(r)?);
    ensure!(
        key as usize <= MAX_KEY && (10..=MAX_DUMP).contains(&bytes) && expires >= 0,
        tr("无效的 Redis 备份记录")
    );
    let mut name = vec![0; key as usize];
    let mut data = vec![0; bytes];
    r.read_exact(&mut name)?;
    r.read_exact(&mut data)?;
    Ok(Some(Record {
        name,
        expires,
        data,
    }))
}

pub struct Snapshot {
    #[expect(
        clippy::disallowed_types,
        reason = "Validated binary records are read by offset from the staged snapshot"
    )]
    file: File,
    pub report: Report,
    pub examples: Vec<(String, usize, bool)>,
}
impl Snapshot {
    #[expect(
        clippy::disallowed_types,
        reason = "Snapshot validation uses std::io::Seek on the blocking import worker"
    )]
    pub fn read(path: &Path, cancel: &CancellationToken) -> Result<Self> {
        let mut source = File::open(path)?;
        let meta = source.metadata()?;
        ensure!(
            meta.is_file() && meta.len() >= 64 && meta.len() <= 64 * 1024 * 1024 * 1024,
            tr("请提供有效的 Redis 备份文件（最大 64 GiB）")
        );
        // Copy exactly what was validated into a private, anonymous file.
        let mut file = tempfile::tempfile()?;
        let mut hash = Sha256::new();
        let mut left = meta.len() - 32;
        let mut buf = vec![0; 128 * 1024];
        while left > 0 {
            check_cancel(cancel)?;
            let n = left.min(buf.len() as u64) as usize;
            source.read_exact(&mut buf[..n])?;
            append(&mut file, &mut hash, &buf[..n])?;
            left -= n as u64;
        }
        ensure!(
            <[u8; 32]>::from(hash.finalize()) == fixed::<32>(&mut source)?,
            tr("备份校验失败，请检查文件完整性")
        );
        file.rewind()?;
        let mut input = BufReader::new(&file);
        ensure!(
            fixed::<{ MAGIC.len() }>(&mut input)? == MAGIC,
            tr("请选择 Tabula 的 Redis 备份")
        );
        let mut report = Report {
            keys: 0,
            bytes: meta.len(),
            expiring: 0,
            skipped: 0,
        };
        let mut examples = vec![];
        let mut unique = BTreeSet::new();
        while let Some(r) = record(&mut input)? {
            check_cancel(cancel)?;
            ensure!(
                unique.insert(<[u8; 32]>::from(Sha256::digest(&r.name))),
                tr("备份包含重复键")
            );
            report.keys += 1;
            if r.expires > 0 {
                report.expiring += 1;
            }
            if examples.len() < 100 {
                examples.push((label(&r.name, 120), r.data.len(), r.expires > 0))
            }
            ensure!(report.keys <= MAX_KEYS, tr("备份超过键数上限"));
        }
        ensure!(
            report.keys > 0
                && u64::from_le_bytes(fixed(&mut input)?) == report.keys as u64
                && input.stream_position()? == meta.len() - 32,
            tr("备份记录数量异常")
        );
        drop(input);
        file.seek(SeekFrom::Start(MAGIC.len() as u64))?;
        Ok(Self {
            file,
            report,
            examples,
        })
    }
    pub async fn restore(self, db: &Source, prefix: &str, readonly: bool) -> Result<Report> {
        ensure!(!readonly, tr("当前连接为只读"));
        let nodes = driver(db)?.primaries().await?;
        let mut input = BufReader::new(self.file);
        let mut keys = 0;
        let mut skipped = 0;
        let mut expiring = 0;
        while let Some(r) = record(&mut input)? {
            let key = [prefix.as_bytes(), &r.name].concat();
            let mut conn = nodes.for_key(&key).connection.clone();
            let mut op = cmd("RESTORE");
            if r.expires > 0 {
                let now = timestamp(cmd("TIME").query_async(&mut conn).await?)?;
                if r.expires <= now {
                    skipped += 1;
                    continue;
                }
                op.arg(key).arg(r.expires).arg(r.data).arg("ABSTTL");
            } else {
                op.arg(key).arg(0).arg(r.data);
            }
            // RESTORE without REPLACE atomically rejects keys created even
            // after preview. Do not overwrite a concurrently added key.
            match op.query_async::<()>(&mut conn).await {
                Ok(()) => {
                    keys += 1;
                    if r.expires > 0 {
                        expiring += 1
                    }
                }
                Err(e) if e.code() == Some("BUSYKEY") => skipped += 1,
                Err(e) => bail!(tf!(
                    "恢复中断，已恢复 {keys} 个键，跳过 {skipped} 个键 · {e}",
                    "The restore was interrupted. {keys} keys restored, {skipped} skipped · {e}"
                )),
            }
        }
        Ok(Report {
            keys,
            skipped,
            bytes: self.report.bytes,
            expiring,
        })
    }
}
