//! Workbook, dBase and columnar sources. These readers operate on local
//! data only. Formulas use the cached workbook value, never a script engine.
use std::{fs::File, io::BufReader, path::Path};

use anyhow::{Context, Result, bail, ensure};
use calamine::{Data, Reader, Sheets};

use super::{
    DbValue, ImportData,
    files::{FileSettings, TextEncoding, check_size, headings},
};
use crate::i18n::{tf, tr};

#[expect(
    clippy::disallowed_types,
    reason = "Calamine requires a synchronous reader implementing std::io::Seek on the import \
              worker"
)]
type Book = Sheets<BufReader<File>>;

fn cell(value: &Data) -> Result<DbValue> {
    Ok(match value {
        Data::Empty => DbValue::Null,
        Data::String(s) | Data::DurationIso(s) => DbValue::Text(s.clone()),
        Data::Int(n) => DbValue::Int(*n),
        Data::Float(n) if n.fract() == 0. && n.abs() <= 9_007_199_254_740_991. => {
            DbValue::Int(*n as i64)
        }
        Data::Float(n) => DbValue::Float(*n),
        Data::Bool(v) => DbValue::Bool(*v),
        Data::DateTimeIso(s) => DbValue::DateTime(s.clone()),
        Data::DateTime(v) if v.is_duration() => {
            DbValue::Text(v.as_duration().context(tr("无法读取时长"))?.to_string())
        }
        Data::DateTime(v) => {
            DbValue::DateTime(v.as_datetime().context(tr("无效的日期"))?.to_string())
        }
        Data::Error(e) => bail!(tf!(
            "单元格错误 {e}，请先在工作表中修复",
            "Cell error {e}. Fix it in the worksheet first"
        )),
    })
}

fn sheet_data(book: &mut Book, name: &str, settings: &FileSettings) -> Result<ImportData> {
    let o = &settings.options;
    // Reject sparse sheets with e.g. one formatted cell at XFD1048576
    // before requesting the dense range from calamine.
    if let Sheets::Xlsx(reader) = book {
        let mut source = reader.worksheet_cells_reader(name)?;
        let (mut first_row, mut first_col, mut last_row, mut last_col) = (u32::MAX, u32::MAX, 0, 0);
        while let Some(cell) = source.next_cell()? {
            let (r, c) = cell.get_position();
            first_row = first_row.min(r);
            first_col = first_col.min(c);
            last_row = last_row.max(r);
            last_col = last_col.max(c);
            check_size(
                (last_row - first_row) as usize + 1,
                (last_col - first_col) as usize + 1,
            )?;
        }
    }
    let range = book.worksheet_range(name)?;
    check_size(range.height(), range.width())?;
    let mut rows = Vec::new();
    let mut columns = Vec::new();
    let (r0, c0) = range.start().unwrap_or_default();
    for (r, record) in range.rows().enumerate().skip(o.skip) {
        if record.iter().all(|v| matches!(v, Data::Empty)) {
            continue;
        }
        let values = record
            .iter()
            .enumerate()
            .map(|(c, v)| {
                cell(v).with_context(|| {
                    tf!(
                        "工作表 {name}，第 {} 行第 {} 列",
                        "Worksheet {name}, row {} column {}",
                        r0 as usize + r + 1,
                        c0 as usize + c + 1
                    )
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if columns.is_empty() {
            columns = headings(&values, o.no_header);
            if !o.no_header {
                continue;
            }
        }
        rows.push(values);
    }
    ensure!(
        !rows.is_empty(),
        tf!(
            "工作表 {name} 没有可导入的数据行",
            "Worksheet {name} has no data rows to import"
        )
    );
    Ok(ImportData { columns, rows })
}

#[expect(
    clippy::disallowed_types,
    reason = "Calamine opens a synchronous Seek reader on the import worker"
)]
pub(super) fn workbook(path: &Path, settings: &mut FileSettings) -> Result<ImportData> {
    if let Ok(mut z) = zip::ZipArchive::new(BufReader::new(File::open(path)?)) {
        // Streaming XLSX writers use data descriptors. In those archives
        // decompressed_size() returns None even for a tiny workbook. Bound
        // the actual bytes as well as the central-directory declarations.
        const MAX: u64 = 512 * 1024 * 1024;
        let mut remaining = MAX;
        for i in 0..z.len() {
            use std::io::{self, Read};
            let entry = z.by_index(i)?;
            ensure!(
                entry.size() <= remaining,
                tr("工作簿解压后超过 512 MiB，请先拆分")
            );
            let len = io::copy(&mut entry.take(remaining + 1), &mut io::sink())?;
            remaining = remaining
                .checked_sub(len)
                .context(tr("工作簿解压后超过 512 MiB，请先拆分"))?;
        }
    }
    let mut book =
        calamine::open_workbook_auto(path).context(tr("无法读取工作簿，请检查格式及加密状态"))?;
    settings.sheets = book.sheet_names();
    if let Some(name) = settings.options.sheet.as_deref() {
        ensure!(
            settings.sheets.iter().any(|s| s == name),
            tf!("找不到工作表 {name}", "Worksheet {name} was not found")
        );
        return sheet_data(&mut book, name, settings);
    }
    let mut error = None;
    for name in &settings.sheets {
        match sheet_data(&mut book, name, settings) {
            Ok(data) => {
                settings.options.sheet = Some(name.clone());
                return Ok(data);
            }
            Err(e) if error.is_none() => error = Some(e),
            Err(_) => {}
        }
    }
    Err(error.unwrap_or_else(|| anyhow::anyhow!(tr("文件没有工作表"))))
}

pub(super) fn dbf(path: &Path, encoding: Option<TextEncoding>) -> Result<ImportData> {
    use dbase::FieldValue as V;
    let mut source = dbase::ReaderBuilder::new();
    if let Some(enc) = encoding {
        source = source.with_encoding(dbase::encoding::EncodingRs::from(enc.encoding()));
    }
    let mut reader = source.open(path)?;
    let columns = reader
        .fields()
        .iter()
        .map(|f| f.name().to_owned())
        .collect::<Vec<_>>();
    let mut rows = Vec::new();
    for record in reader.iter_records() {
        let mut record = record?;
        check_size(rows.len() + 1, columns.len())?;
        rows.push(
            columns
                .iter()
                .map(|name| -> Result<DbValue> {
                    let value = record.remove(name).with_context(|| {
                        tf!(
                            "DBF 字段缺失或重名 · {name}",
                            "A DBF field is missing or duplicate · {name}"
                        )
                    })?;
                    Ok(match value {
                        V::Character(Some(s)) | V::Memo(s) => DbValue::Text(s),
                        V::Character(None)
                        | V::Date(None)
                        | V::Logical(None)
                        | V::Numeric(None)
                        | V::Float(None) => DbValue::Null,
                        V::Logical(Some(b)) => DbValue::Bool(b),
                        V::Date(Some(v)) => {
                            DbValue::DateTime(chrono::NaiveDate::from(v).to_string())
                        }
                        V::DateTime(v) => {
                            DbValue::DateTime(chrono::NaiveDateTime::from(v).to_string())
                        }
                        V::Numeric(Some(n)) | V::Currency(n) | V::Double(n) => DbValue::Float(n),
                        V::Float(Some(f)) => DbValue::Float(f as f64),
                        V::Integer(n) => DbValue::Int(n.into()),
                    })
                })
                .collect::<Result<Vec<_>>>()?,
        );
    }
    Ok(ImportData { columns, rows })
}

fn parquet_value(field: parquet::record::Field) -> Result<DbValue> {
    use parquet::record::Field::*;
    Ok(match field {
        Null => DbValue::Null,
        Bool(b) => DbValue::Bool(b),
        Byte(n) => DbValue::Int(n.into()),
        Short(n) => DbValue::Int(n.into()),
        Int(n) => DbValue::Int(n.into()),
        Long(n) => DbValue::Int(n),
        UByte(n) => DbValue::Int(n.into()),
        UShort(n) => DbValue::Int(n.into()),
        UInt(n) => DbValue::Int(n.into()),
        ULong(n) => i64::try_from(n)
            .map(DbValue::Int)
            .unwrap_or_else(|_| DbValue::Text(n.to_string())),
        Float16(n) => DbValue::Float(n.to_f64()),
        Float(n) => DbValue::Float(n.into()),
        Double(n) => DbValue::Float(n),
        Decimal(_) => DbValue::Text(field.to_string()),
        Str(s) => DbValue::Text(s),
        Bytes(v) => DbValue::Bytes(v.data().to_vec()),
        Date(n) => DbValue::DateTime(
            chrono::DateTime::UNIX_EPOCH
                .date_naive()
                .checked_add_signed(chrono::TimeDelta::days(i64::from(n)))
                .context(tr("日期超出可用范围"))?
                .to_string(),
        ),
        TimeMillis(n) if !(0..86_400_000).contains(&n) => bail!(tr("无效的毫秒时间")),
        TimeMicros(n) if !(0..86_400_000_000).contains(&n) => bail!(tr("无效的微秒时间")),
        TimeMillis(n) => DbValue::DateTime(
            chrono::NaiveTime::from_num_seconds_from_midnight_opt(
                (n / 1000) as u32,
                (n % 1000) as u32 * 1_000_000,
            )
            .context(tr("无效的时间"))?
            .to_string(),
        ),
        TimeMicros(n) => DbValue::DateTime(
            chrono::NaiveTime::from_num_seconds_from_midnight_opt(
                (n / 1_000_000) as u32,
                (n % 1_000_000) as u32 * 1000,
            )
            .context(tr("无效的时间"))?
            .to_string(),
        ),
        TimestampMillis(n) => DbValue::DateTime(
            chrono::DateTime::from_timestamp_millis(n)
                .context(tr("时间戳超出范围"))?
                .naive_utc()
                .to_string(),
        ),
        TimestampMicros(n) => DbValue::DateTime(
            chrono::DateTime::from_timestamp_micros(n)
                .context(tr("时间戳超出范围"))?
                .naive_utc()
                .to_string(),
        ),
        Group(_) | ListInternal(_) | MapInternal(_) => {
            DbValue::Json(field.to_json_value().to_string())
        }
    })
}

#[expect(
    clippy::disallowed_types,
    reason = "Parquet uses std::fs::File as a random-access ChunkReader on the import worker"
)]
pub(super) fn parquet(path: &Path) -> Result<ImportData> {
    use parquet::file::reader::{FileReader, SerializedFileReader};
    let reader = SerializedFileReader::new(File::open(path)?)?;
    let meta = reader.metadata();
    let columns = meta
        .file_metadata()
        .schema()
        .get_fields()
        .iter()
        .map(|f| f.name().to_owned())
        .collect::<Vec<_>>();
    let count = usize::try_from(meta.file_metadata().num_rows())?;
    check_size(count, columns.len())?;
    let size = meta
        .row_groups()
        .iter()
        .try_fold(0u64, |n, g| n.checked_add(g.total_byte_size() as u64));
    ensure!(
        size.is_some_and(|v| v <= 512 * 1024 * 1024),
        tr("Parquet 解压后超过 512 MiB，请先拆分")
    );
    let mut rows = Vec::new();
    for record in reader.get_row_iter(None)? {
        let fields = record?.into_columns();
        ensure!(
            fields.iter().map(|(name, _)| name).eq(columns.iter()),
            tr("Parquet 行中的字段与结构不一致")
        );
        check_size(rows.len() + 1, columns.len())?;
        rows.push(
            fields
                .into_iter()
                .map(|(_, field)| parquet_value(field))
                .collect::<Result<Vec<_>>>()?,
        );
    }
    ensure!(rows.len() == count, tr("Parquet 行数与元数据不匹配"));
    Ok(ImportData { columns, rows })
}
