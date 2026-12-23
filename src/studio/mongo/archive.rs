//! All restores stage validated records privately. Nothing is extracted by
//! archive path and source files are never consulted again after preview.
use std::{
    fs::File,
    io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
};

use anyhow::bail;
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

use super::*;
use crate::i18n::{list_separator, tf, tr};
const MAX_DOC: usize = 16 * 1024 * 1024;
const MAX_COUNT: usize = 1000;
const MAX_STAGE: u64 = 16 * 1024 * 1024 * 1024;
const MAGIC: &str = "Tabula/MongoDB/1";
#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub enum Format {
    Json,
    Lines,
    Bson,
    Archive,
}
impl Format {
    pub const ALL: [Self; 4] = [Self::Json, Self::Lines, Self::Bson, Self::Archive];
    pub fn label(self) -> &'static str {
        match self {
            Self::Json => tr("扩展 JSON 数组"),
            Self::Lines => tr("逐行 JSON"),
            Self::Bson => tr("原始 BSON"),
            Self::Archive => tr("集合备份 ZIP"),
        }
    }
    pub fn file(self) -> &'static str {
        match self {
            Self::Json => "collection.json",
            Self::Lines => "collection.ndjson",
            Self::Bson => "collection.bson",
            Self::Archive => "mongodb.zip",
        }
    }
}

pub struct ResultInfo {
    pub documents: u64,
    pub collections: Vec<String>,
    pub notes: Vec<String>,
}

fn index_spec(mut index: Document) -> Result<Option<Document>> {
    let name = index.get_str("name")?;
    if name == "_id_" {
        return Ok(None);
    }
    ensure!(
        !name.trim().is_empty() && !name.contains('\0'),
        tr("索引名称无效")
    );
    let keys = index.get_document("key")?;
    ensure!(!keys.is_empty() && keys.len() <= 32, tr("索引键无效"));
    if keys.contains_key("_fts") {
        let weights = index.get_document("weights")?;
        let mut keys2 = doc! {};
        for (k, v) in keys {
            match k.as_str() {
                "_fts" => {
                    for label in weights.keys() {
                        keys2.insert(label, "text");
                    }
                }
                "_ftsx" => (),
                _ => {
                    keys2.insert(k, v.clone());
                }
            }
        }
        index.insert("key", keys2);
    }
    let mut spec = doc! {};
    for field in [
        "key",
        "name",
        "unique",
        "sparse",
        "expireAfterSeconds",
        "partialFilterExpression",
        "wildcardProjection",
        "hidden",
        "weights",
        "default_language",
        "language_override",
        "textIndexVersion",
        "2dsphereIndexVersion",
        "bits",
        "min",
        "max",
        "bucketSize",
        "collation",
    ] {
        if let Some(val) = index.remove(field) {
            spec.insert(field, val);
        }
    }
    Ok(Some(spec))
}

pub async fn export(
    db: &Source,
    names: Vec<String>,
    filter: &str,
    format: Format,
    path: &Path,
    cancel: &CancellationToken,
) -> Result<ResultInfo> {
    ensure!(
        !names.is_empty() && names.len() <= MAX_COUNT,
        tf!(
            "请选择 1 至 {MAX_COUNT} 个集合",
            "Select 1 to {MAX_COUNT} collections"
        )
    );
    ensure!(
        names.len() == 1 || format == Format::Archive,
        tr("多集合备份需要 ZIP 格式")
    );
    for n in &names {
        collection(n)?
    }
    let db = database(db)?;
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context(tr("未指定目录"))?)?;
    let mut count = 0;
    let mut notes = vec![];
    if format == Format::Archive {
        ensure!(filter.trim().is_empty(), tr("完整备份不能应用筛选条件"));
        let mut zip = ZipWriter::new(file.as_file_mut());
        let options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .large_file(true);
        let mut entries = vec![];
        for (i, name) in names.iter().enumerate() {
            check_cancel(cancel)?;
            let mut catalog = db
                .run_cursor_command(doc! {"listCollections":1,"filter":{"name":name}})
                .await?;
            let info = catalog.try_next().await?.context(tr("集合已被移除"))?;
            ensure!(
                info.get_str("type")? == "collection",
                tf!(
                    "仅支持普通集合 · {name}",
                    "Only regular collections are supported · {name}"
                )
            );
            if let Ok(opts) = info.get_document("options")
                && !opts.is_empty()
            {
                notes.push(tf!(
                    "{name} 的集合配置需要另行设置 · {}",
                    "The collection options of {name} must be set separately · {}",
                    opts.keys()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(list_separator())
                ));
            }
            let mut idx = db.run_cursor_command(doc! {"listIndexes":name}).await?;
            let mut indexes = vec![];
            while let Some(index) = idx.try_next().await? {
                if let Some(spec) = index_spec(index)? {
                    indexes.push(spec)
                }
            }
            zip.start_file(format!("collections/{i:04}.bson"), options)?;
            let n = write_collection(&db, name, doc! {}, Format::Bson, &mut zip, cancel).await?;
            entries.push(doc! {"name":name,"count":n as i64,"indexes":indexes});
            count += n;
        }
        zip.start_file("manifest.bson", options)?;
        doc!{"format":MAGIC,"database":db.name(),"createdAt":bson::DateTime::now(),"entries":entries,"notes":&notes}.to_writer(&mut zip)?;
        zip.finish()?;
    } else {
        let filter = if filter.trim().is_empty() {
            doc! {}
        } else {
            parse_document(filter)?
        };
        let mut writer = BufWriter::new(file.as_file_mut());
        count = write_collection(&db, &names[0], filter, format, &mut writer, cancel).await?;
        writer.flush()?;
    }
    check_cancel(cancel)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(ResultInfo {
        documents: count,
        collections: names,
        notes,
    })
}

async fn write_collection<W: Write + Send>(
    db: &Database,
    name: &str,
    filter: Document,
    format: Format,
    writer: &mut W,
    cancel: &CancellationToken,
) -> Result<u64> {
    let mut cursor = db
        .collection::<Document>(name)
        .find(filter)
        .batch_size(256)
        .await?;
    let mut count = 0;
    if format == Format::Json {
        writer.write_all(b"[\n")?;
    }
    while let Some(d) = cursor.try_next().await? {
        check_cancel(cancel)?;
        match format {
            Format::Bson => d.to_writer(&mut *writer)?,
            Format::Json | Format::Lines => {
                if format == Format::Json && count != 0 {
                    writer.write_all(b",\n")?;
                }
                serde_json::to_writer(&mut *writer, &Bson::Document(d).into_canonical_extjson())?;
                if format == Format::Lines {
                    writer.write_all(b"\n")?;
                }
            }
            Format::Archive => bail!(tr("无效的集合编码")),
        }
        count += 1;
    }
    if format == Format::Json {
        writer.write_all(b"\n]\n")?
    }
    Ok(count)
}

pub struct Import {
    #[expect(
        clippy::disallowed_types,
        reason = "The BSON decoder reads from the exact staged input validated on the import \
                  worker"
    )]
    staged: File,
    pub entries: Vec<Entry>,
    pub archive: bool,
    pub size: u64,
    pub notes: Vec<String>,
}
pub struct Entry {
    pub name: String,
    pub count: u64,
    pub indexes: Vec<Document>,
    pub example: String,
}

fn read_bson(r: &mut impl BufRead) -> Result<Option<Document>> {
    if r.fill_buf()?.is_empty() {
        return Ok(None);
    }
    let mut header = [0u8; 4];
    r.read_exact(&mut header)
        .context(tr("BSON 文档长度不完整"))?;
    let len = u32::from_le_bytes(header) as usize;
    ensure!((5..=MAX_DOC).contains(&len), tr("BSON 长度无效"));
    let mut bytes = vec![0; len];
    bytes[..4].copy_from_slice(&header);
    r.read_exact(&mut bytes[4..])
        .context(tr("BSON 文档被截断"))?;
    Ok(Some(bson::from_slice(&bytes)?))
}

fn scan_json<R: Read>(
    reader: R,
    array: bool,
    mut emit: impl FnMut(Document) -> Result<()>,
) -> Result<()> {
    fn convert(v: Value) -> Result<Document> {
        ensure!(v.is_object(), tr("每一条数据必须是 JSON 对象"));
        parse_document(&serde_json::to_string(&v)?)
    }
    if array {
        use serde::de::{Deserializer as _, SeqAccess, Visitor};
        struct Array<F>(F);
        impl<'de, F> Visitor<'de> for Array<F>
        where
            F: FnMut(Document) -> Result<()>,
        {
            type Value = ();
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(tr("扩展 JSON 对象数组"))
            }
            fn visit_seq<A: SeqAccess<'de>>(
                mut self,
                mut seq: A,
            ) -> std::result::Result<(), A::Error> {
                while let Some(item) = seq.next_element::<Value>()? {
                    convert(item)
                        .and_then(&mut self.0)
                        .map_err(serde::de::Error::custom)?;
                }
                Ok(())
            }
        }
        let mut d = serde_json::Deserializer::from_reader(reader);
        d.deserialize_seq(Array(emit))?;
        d.end()?;
    } else {
        for v in serde_json::Deserializer::from_reader(reader).into_iter::<Value>() {
            emit(convert(v?)?)?
        }
    }
    Ok(())
}

impl Import {
    #[expect(
        clippy::disallowed_types,
        reason = "ZipArchive requires Read + Seek on the import worker"
    )]
    pub fn preview(path: &Path, format: Format, cancel: &CancellationToken) -> Result<Self> {
        let source = File::open(path)?;
        ensure!(source.metadata()?.is_file(), tr("请选择普通数据文件"));
        let mut staged = tempfile::tempfile()?;
        let mut writer = BufWriter::new(&mut staged);
        let mut size = 0;
        let mut entries = vec![];
        let mut notes = vec![];
        let mut record = |entry: &mut Entry, d: Document| -> Result<()> {
            check_cancel(cancel)?;
            let bytes = bson::to_vec(&d)?;
            ensure!(bytes.len() <= MAX_DOC, tr("单个文档超过 16 MiB"));
            size += bytes.len() as u64;
            ensure!(size <= MAX_STAGE, tr("临时文件超过 16 GiB，请拆分备份"));
            if entry.count == 0 {
                entry.example = d
                    .iter()
                    .take(5)
                    .map(|(name, v)| format!("{name} · {}", short(v, 35)))
                    .collect::<Vec<_>>()
                    .join("   ");
            }
            writer.write_all(&bytes)?;
            entry.count += 1;
            Ok(())
        };
        if format == Format::Archive {
            let mut archive = ZipArchive::new(source)?;
            ensure!(archive.len() <= MAX_COUNT + 1, tr("集合过多"));
            let manifest = {
                let mut r = BufReader::new(
                    archive
                        .by_name("manifest.bson")
                        .context(tr("未找到 MongoDB 备份清单"))?,
                );
                let doc = read_bson(&mut r)?.context(tr("清单为空"))?;
                ensure!(r.fill_buf()?.is_empty(), tr("备份清单包含多余数据"));
                doc
            };
            ensure!(
                manifest.get_str("format")? == MAGIC,
                tr("不支持的 MongoDB 备份版本")
            );
            let records = manifest.get_array("entries")?;
            ensure!(
                !records.is_empty() && records.len() + 1 == archive.len(),
                tr("备份清单与数据文件不匹配")
            );
            let mut unique = BTreeSet::new();
            for (i, record_meta) in records.iter().enumerate() {
                let info = record_meta.as_document().context(tr("集合元数据无效"))?;
                let name = info.get_str("name")?.to_owned();
                collection(&name)?;
                ensure!(unique.insert(name.clone()), tr("集合名称重复"));
                let count = u64::try_from(info.get_i64("count")?)?;
                let mut indexes = vec![];
                for index in info.get_array("indexes")? {
                    if let Some(spec) =
                        index_spec(index.as_document().context(tr("索引格式错误"))?.clone())?
                    {
                        indexes.push(spec)
                    }
                }
                let mut entry = Entry {
                    name,
                    count: 0,
                    indexes,
                    example: String::new(),
                };
                let mut r = BufReader::new(archive.by_name(&format!("collections/{i:04}.bson"))?);
                while let Some(doc) = read_bson(&mut r)? {
                    record(&mut entry, doc)?
                }
                ensure!(
                    count == entry.count,
                    tf!(
                        "{} 的记录数与清单不符",
                        "The number of records in {} does not match the manifest",
                        entry.name
                    )
                );
                entries.push(entry);
            }
            if let Ok(list) = manifest.get_array("notes") {
                notes.extend(list.iter().filter_map(|v| v.as_str().map(str::to_owned)))
            }
        } else {
            let mut entry = Entry {
                name: String::new(),
                count: 0,
                indexes: vec![],
                example: String::new(),
            };
            let mut r = BufReader::new(source);
            if format == Format::Bson {
                while let Some(doc) = read_bson(&mut r)? {
                    record(&mut entry, doc)?
                }
            } else {
                if r.fill_buf()?.starts_with(&[239, 187, 191]) {
                    r.consume(3);
                }
                scan_json(r, format == Format::Json, |doc| record(&mut entry, doc))?;
            }
            entries.push(entry);
        }
        check_cancel(cancel)?;
        writer.flush()?;
        drop(writer);
        staged.seek(SeekFrom::Start(0))?;
        Ok(Self {
            staged,
            entries,
            archive: format == Format::Archive,
            size,
            notes,
        })
    }
    pub fn documents(&self) -> u64 {
        self.entries.iter().map(|e| e.count).sum()
    }
    pub fn ttl(&self) -> bool {
        self.entries.iter().any(|e| {
            e.indexes
                .iter()
                .any(|i| i.contains_key("expireAfterSeconds"))
        })
    }
    pub fn targets(&self, target: &str) -> Result<Vec<String>> {
        self.entries
            .iter()
            .map(|e| {
                let n = if self.archive {
                    format!("{target}{}", e.name)
                } else {
                    target.to_owned()
                };
                collection(&n)?;
                Ok(n)
            })
            .collect()
    }
    pub async fn restore(
        self,
        db: &Source,
        target: &str,
        restore_indexes: bool,
        ttl: bool,
        read_only: bool,
    ) -> Result<ResultInfo> {
        ensure!(!read_only, tr("当前连接为只读"));
        let handle = database(db)?;
        let names = self.targets(target)?;
        let existing = handle
            .list_collection_names()
            .await?
            .into_iter()
            .collect::<BTreeSet<_>>();
        for name in &names {
            ensure!(
                !existing.contains(name),
                tf!(
                    "集合 {name} 已存在，不会覆盖。请更换目标名称或前缀",
                    "Collection {name} exists and will not be overwritten. Change the target name \
                     or prefix"
                )
            );
        }
        let mut staged = BufReader::new(self.staged);
        let mut notes = self.notes;
        let mut done = vec![];
        let mut count = 0;
        for (entry, name) in self.entries.into_iter().zip(names) {
            // The server checks dropTarget at the final rename, closing the
            // race with a collection created after the existence check.
            let temp = format!("tabula_load_{}", bson::oid::ObjectId::new().to_hex());
            let temp_collection = handle.collection::<Document>(&temp);
            handle.create_collection(&temp).await.with_context(|| {
                tf!(
                    "无法创建临时集合，已完成 {} 个集合",
                    "Cannot create a temporary collection. {} collections were completed",
                    done.len()
                )
            })?;
            let result=async{
                let mut data=Vec::with_capacity(256);
                let mut size=0;
                for _ in 0..entry.count{
                    let d=read_bson(&mut staged)?.context(tr("已核对的数据不完整"))?;
                    size+=bson::to_vec(&d)?.len();
                    data.push(d);
                    if data.len()>=256||size>=8*1024*1024 {
                        temp_collection.insert_many(&data).ordered(true).await?;
                        size=0;data.clear();
                    }
                }
                if !data.is_empty(){temp_collection.insert_many(data).ordered(true).await?;}
                if restore_indexes{
                    let mut indexes=vec![];
                    for index in entry.indexes{
                        if index.contains_key("expireAfterSeconds")&&!ttl{
                            notes.push(tf!("{name} · 跳过 TTL 索引 {}", "{name} · TTL index {} skipped",index.get_str("name").unwrap_or_default()));
                        }else{indexes.push(index)}
                    }
                    if !indexes.is_empty(){
                        handle.run_command(doc!{"createIndexes":&temp,"indexes":indexes}).await?;
                    }
                }
                let db_name=handle.name();
                handle.client().database("admin").run_command(doc!{
                    "renameCollection":format!("{db_name}.{temp}"),"to":format!("{db_name}.{name}"),"dropTarget":false
                }).await?;
                Ok::<_,anyhow::Error>(())
            }.await;
            if let Err(error) = result {
                let cleanup = temp_collection.drop().await;
                let note = if cleanup.is_ok() {
                    String::new()
                } else {
                    tf!(
                        "，请核对临时集合 {temp}",
                        ", check temporary collection {temp}"
                    )
                };
                bail!(tf!(
                    "恢复 {name} 失败，已完成 {} 个集合{note} · {error:#}",
                    "Could not restore {name}. {} collections were completed{note} · {error:#}",
                    done.len()
                ))
            }
            count += entry.count;
            done.push(name);
        }
        Ok(ResultInfo {
            documents: count,
            collections: done,
            notes,
        })
    }
}
