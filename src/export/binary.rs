//! Keep binary encoders open across pages. A new page must fit the schema
//! inferred from the first page, or the temporary output is discarded.
use std::{
    fs::File,
    io::{BufWriter, Read, Seek, SeekFrom},
    sync::{Arc, atomic::AtomicU64},
};

use anyhow::{Context, Result, bail, ensure};
use parquet::{
    basic::{Compression, LogicalType, Repetition, Type as Physical},
    data_type::{BoolType, ByteArray, ByteArrayType, DoubleType, Int64Type},
    file::{properties::WriterProperties, writer::SerializedFileWriter},
    schema::types::Type,
};
use tokio_util::sync::CancellationToken;

use super::{DbValue, QueryResultSet, StreamFormat, export_checkpoint};
use crate::i18n::{tf, tr};

/// The byte that closes a dBase file.
const DBF_END: u8 = 0x1a;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum CellType {
    Boolean,
    Integer,
    Float,
    Bytes,
    Text,
}
impl CellType {
    fn infer(result: &QueryResultSet, index: usize) -> Self {
        let mut kind = None;
        let mut precise = true;
        for row in result.rows.iter() {
            let next = match &row[index] {
                DbValue::Null => continue,
                DbValue::Bool(_) => Self::Boolean,
                DbValue::Int(n) => {
                    precise &= n.unsigned_abs() <= 9_007_199_254_740_991;
                    Self::Integer
                }
                DbValue::Float(_) => Self::Float,
                DbValue::Bytes(_) => Self::Bytes,
                _ => Self::Text,
            };
            kind = Some(match (kind, next) {
                (None, new) => new,
                (Some(a), b) if a == b => a,
                (Some(Self::Float), Self::Integer) | (Some(Self::Integer), Self::Float) => {
                    Self::Float
                }
                _ => Self::Text,
            });
        }
        if kind == Some(Self::Float) && !precise {
            Self::Text
        } else {
            kind.unwrap_or(Self::Text)
        }
    }
    fn parquet(self, name: &str) -> Result<Arc<Type>> {
        let physical = match self {
            Self::Boolean => Physical::BOOLEAN,
            Self::Integer => Physical::INT64,
            Self::Float => Physical::DOUBLE,
            Self::Bytes | Self::Text => Physical::BYTE_ARRAY,
        };
        let ty = Type::primitive_type_builder(name, physical)
            .with_repetition(Repetition::OPTIONAL)
            .with_logical_type((self == Self::Text).then_some(LogicalType::String))
            .build()?;
        Ok(Arc::new(ty))
    }
}

#[expect(
    clippy::disallowed_types,
    reason = "DBF requires std::io::Write + Seek and Parquet uses a synchronous serialized writer"
)]
enum Encoder {
    Parquet(Box<SerializedFileWriter<File>>),
    /// The second handle checks the end of the file, because this writer only flushes on drop.
    Dbf(Box<dbase::TableWriter<BufWriter<File>>>, File),
}
pub(super) struct Binary {
    types: Vec<CellType>,
    encoder: Encoder,
    written: u64,
}
impl Binary {
    #[expect(
        clippy::disallowed_types,
        reason = "These encoders take ownership of the same synchronous file used by the export \
                  stream"
    )]
    pub(super) fn new(format: StreamFormat, file: File, result: &QueryResultSet) -> Result<Self> {
        let types = (0..result.columns.len())
            .map(|i| CellType::infer(result, i))
            .collect::<Vec<_>>();
        let encoder = match format {
            StreamFormat::Parquet => {
                let fields = result
                    .columns
                    .iter()
                    .zip(&types)
                    .map(|(c, t)| t.parquet(&c.name))
                    .collect::<Result<Vec<_>>>()?;
                let schema = Arc::new(
                    Type::group_type_builder("tabula")
                        .with_fields(fields)
                        .build()?,
                );
                let props = Arc::new(
                    WriterProperties::builder()
                        .set_compression(Compression::SNAPPY)
                        .build(),
                );
                Encoder::Parquet(Box::new(SerializedFileWriter::new(file, schema, props)?))
            }
            StreamFormat::Dbf => {
                ensure!(types.len() <= 255, tr("DBF 最多支持 255 列"));
                let mut builder = dbase::TableWriterBuilder::with_encoding(dbase::Unicode);
                for (c, kind) in result.columns.iter().zip(&types) {
                    ensure!(
                        !c.name.contains('\0') && c.name.trim() == c.name,
                        tr("DBF 不接受含空字符或首尾空格的字段名")
                    );
                    let field = dbase::FieldName::try_from(c.name.as_str()).map_err(|_| {
                        anyhow::anyhow!(tf!(
                            "DBF 字段名最多 11 字节，请用列别名缩短 {}",
                            "A DBF column name has at most 11 bytes. Shorten {} with a column \
                             alias",
                            c.name
                        ))
                    })?;
                    builder = match kind {
                        CellType::Boolean => builder.add_logical_field(field),
                        // dBase numeric fields go through double precision on
                        // import. Text keeps long identifiers and decimals intact.
                        _ => builder.add_character_field(field, 254),
                    };
                }
                let check = file.try_clone()?;
                let writer = builder.build_with_dest(BufWriter::new(file));
                Encoder::Dbf(Box::new(writer), check)
            }
            _ => unreachable!(),
        };
        Ok(Self {
            encoder,
            types,
            written: 0,
        })
    }
    pub(super) fn page(
        &mut self,
        result: &QueryResultSet,
        cancel: Option<&CancellationToken>,
        progress: Option<&AtomicU64>,
    ) -> Result<()> {
        match &mut self.encoder {
            Encoder::Parquet(writer) => {
                for chunk in result.rows.chunks(8192) {
                    let mut group = writer.next_row_group()?;
                    for (i, kind) in self.types.iter().enumerate() {
                        export_checkpoint(cancel, None)?;
                        let field = &result.columns[i].name;
                        let mut col = group.next_column()?.context(tr("Parquet 字段数量不匹配"))?;
                        let levels = chunk
                            .iter()
                            .map(|row| i16::from(!matches!(row[i], DbValue::Null)))
                            .collect::<Vec<_>>();
                        let cells = chunk
                            .iter()
                            .map(|row| &row[i])
                            .filter(|v| !matches!(v, DbValue::Null));
                        let mismatch = || {
                            anyhow::anyhow!(tf!(
                                "字段 {field} 的值与首批类型不一致，请在 SQL \
                                 中转换为统一类型后导出",
                                "The values of column {field} do not match the type of the first \
                                 batch. Convert them to one type in SQL before you export"
                            ))
                        };
                        let count = match kind {
                            CellType::Boolean => {
                                let data = cells
                                    .map(|v| {
                                        if let DbValue::Bool(v) = v {
                                            Ok(*v)
                                        } else {
                                            Err(mismatch())
                                        }
                                    })
                                    .collect::<Result<Vec<_>>>()?;
                                col.typed::<BoolType>()
                                    .write_batch(&data, Some(&levels), None)?
                            }
                            CellType::Integer => {
                                let data = cells
                                    .map(|v| {
                                        if let DbValue::Int(v) = v {
                                            Ok(*v)
                                        } else {
                                            Err(mismatch())
                                        }
                                    })
                                    .collect::<Result<Vec<_>>>()?;
                                col.typed::<Int64Type>()
                                    .write_batch(&data, Some(&levels), None)?
                            }
                            CellType::Float => {
                                let data = cells
                                    .map(|v| match v {
                                        DbValue::Float(f) => Ok(*f),
                                        DbValue::Int(n)
                                            if n.unsigned_abs() <= 9_007_199_254_740_991 =>
                                        {
                                            Ok(*n as f64)
                                        }
                                        _ => Err(mismatch()),
                                    })
                                    .collect::<Result<Vec<_>>>()?;
                                col.typed::<DoubleType>()
                                    .write_batch(&data, Some(&levels), None)?
                            }
                            CellType::Bytes | CellType::Text => {
                                let data = cells
                                    .map(|v| match (kind, v) {
                                        (CellType::Bytes, DbValue::Bytes(b)) => {
                                            Ok(ByteArray::from(b.clone()))
                                        }
                                        (CellType::Bytes, _) => Err(mismatch()),
                                        _ => Ok(ByteArray::from(v.display().into_bytes())),
                                    })
                                    .collect::<Result<Vec<_>>>()?;
                                col.typed::<ByteArrayType>().write_batch(
                                    &data,
                                    Some(&levels),
                                    None,
                                )?
                            }
                        };
                        ensure!(
                            count == levels.iter().filter(|&&l| l != 0).count(),
                            tr("Parquet 写入列不完整")
                        );
                        col.close()?;
                    }
                    group.close()?;
                    self.written += chunk.len() as u64;
                    if let Some(p) = progress {
                        p.fetch_add(chunk.len() as u64, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
            Encoder::Dbf(writer, _) => {
                for row in result.rows.iter() {
                    ensure!(self.written < u32::MAX as u64, tr("DBF 记录数超过限制"));
                    let mut record = dbase::Record::default();
                    for ((c, kind), v) in result.columns.iter().zip(&self.types).zip(row) {
                        let value = match (kind, v) {
                            (CellType::Boolean, DbValue::Null) => dbase::FieldValue::Logical(None),
                            (CellType::Boolean, DbValue::Bool(b)) => {
                                dbase::FieldValue::Logical(Some(*b))
                            }
                            (CellType::Boolean, _) => bail!(tf!(
                                "DBF 逻辑值类型不匹配 · {}",
                                "A DBF logical value has the wrong type · {}",
                                c.name
                            )),
                            (_, DbValue::Null) => dbase::FieldValue::Character(None),
                            _ => {
                                let s = v.display();
                                ensure!(
                                    s.len() <= 254 && !s.contains('\0'),
                                    tf!(
                                        "DBF 第 {} 行的 {} 含空字符或超过 254 字节，请改用 Parquet",
                                        "DBF row {}, column {} has null characters or exceeds 254 \
                                         bytes. Use Parquet instead",
                                        self.written + 1,
                                        c.name
                                    )
                                );
                                dbase::FieldValue::Character(Some(s))
                            }
                        };
                        record.insert(c.name.clone(), value);
                    }
                    writer.write_record(&record)?;
                    self.written += 1;
                    export_checkpoint(cancel, progress)?;
                }
            }
        }
        Ok(())
    }
    pub(super) fn finish(self) -> Result<()> {
        match self.encoder {
            Encoder::Dbf(mut w, mut check) => {
                w.finalize()?;
                drop(w);
                let mut last = [0];
                check.seek(SeekFrom::End(-1))?;
                check.read_exact(&mut last)?;
                ensure!(last == [DBF_END], tr("DBF 文件未完整写入"));
            }
            Encoder::Parquet(w) => {
                w.close()?;
            }
        }
        Ok(())
    }
}
