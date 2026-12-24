//! Microsoft Access tables (`.mdb`, `.accdb`). The reader is pure Rust, so it
//! needs neither Access nor an ODBC driver. Each table is offered the way a
//! workbook offers its sheets.
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail, ensure};
use chrono::{NaiveDate, NaiveDateTime, TimeDelta};
use jetdb::{
    FileError, PageReader,
    data::{TableRows, Value, calculated_column_types},
    find_table, read_catalog, read_table_def, table_names,
};

use super::{
    DbValue, ImportData,
    files::{FileSettings, check_size},
};
use crate::i18n::{tf, tr};

/// Attachments and memo fields can make few rows very large.
const MAX_CONTENT: usize = 512 * 1024 * 1024;

fn explain(error: FileError) -> anyhow::Error {
    match error {
        FileError::PasswordRequired | FileError::InvalidPassword => {
            anyhow!(tr("Access 数据库设有密码，请先在 Access 中移除密码再导入"))
        }
        other => anyhow!(tf!(
            "无法读取 Access 数据库：{other}",
            "Cannot read the Access database: {other}"
        )),
    }
}

/// Access counts days from 1899-12-30. For dates before that day the
/// fraction still counts forward from midnight.
fn timestamp(days: f64) -> Result<NaiveDateTime> {
    ensure!(
        days.is_finite() && (-657_434. ..2_958_466.).contains(&days),
        tr("日期超出 Access 的可用范围")
    );
    let whole = days.trunc();
    let millis = ((days - whole).abs() * 86_400_000.).round();
    NaiveDate::from_ymd_opt(1899, 12, 30)
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .and_then(|d| d.checked_add_signed(TimeDelta::try_days(whole as i64)?))
        .and_then(|d| d.checked_add_signed(TimeDelta::try_milliseconds(millis as i64)?))
        .context(tr("日期超出可用范围"))
}

fn value(source: Value) -> Result<DbValue> {
    Ok(match source {
        Value::Null => DbValue::Null,
        Value::Bool(v) => DbValue::Bool(v),
        Value::Byte(v) => DbValue::Int(v.into()),
        Value::Int(v) => DbValue::Int(v.into()),
        Value::Long(v) => DbValue::Int(v.into()),
        Value::BigInt(v) => DbValue::Int(v),
        Value::Float(v) => DbValue::Float(v.into()),
        Value::Double(v) => DbValue::Float(v),
        // Exact numbers stay text so that no digit is lost before the
        // target column parses them.
        Value::Text(v) | Value::Money(v) | Value::Numeric(v) => DbValue::Text(v),
        Value::Guid(v) => DbValue::Text(v.trim_matches(['{', '}']).to_owned()),
        Value::Binary(v) => DbValue::Bytes(v),
        Value::Timestamp(v) => DbValue::DateTime(timestamp(v)?.to_string()),
        Value::DateTimeExtended(v) => DbValue::DateTime(v),
        other => bail!(tf!(
            "不支持的 Access 数据类型：{other:?}",
            "Unsupported Access data type: {other:?}"
        )),
    })
}

fn weight(value: &DbValue) -> usize {
    match value {
        DbValue::Text(s) | DbValue::DateTime(s) | DbValue::Json(s) => s.len(),
        DbValue::Bytes(b) => b.len(),
        _ => 8,
    }
}

fn table_data(reader: &mut PageReader, name: &str) -> Result<ImportData> {
    let catalog = read_catalog(reader).map_err(explain)?;
    let entry = find_table(&catalog, name).map_err(explain)?;
    let table = read_table_def(reader, &entry.name, entry.table_page).map_err(explain)?;
    // Design order is what the user sees in Access; storage order is not.
    let mut shown = table
        .columns
        .iter()
        .enumerate()
        .filter(|(_, c)| c.is_shown(false))
        .collect::<Vec<_>>();
    shown.sort_by_key(|(_, c)| c.display_index);
    if let Some((_, column)) = shown.iter().find(|(_, c)| c.complex_id.is_some()) {
        bail!(tf!(
            "字段 {} 是附件或多值字段，无法放入单个单元格，请先在 Access 中拆分",
            "Column {} is an attachment or multi-value field and does not fit in one cell. Split \
             it in Access first",
            column.name
        ));
    }
    let positions = shown.iter().map(|(i, _)| *i).collect::<Vec<_>>();
    let columns = shown
        .iter()
        .map(|(_, c)| c.name.clone())
        .collect::<Vec<_>>();
    let calculated = calculated_column_types(reader, &table);
    let mut source = TableRows::new(&table, &calculated).with_columns(&positions);
    let mut rows = Vec::new();
    let mut content = 0usize;
    while let Some(mut record) = source.next_row(reader).map_err(explain)? {
        check_size(rows.len() + 1, columns.len())?;
        let row = positions
            .iter()
            .zip(&columns)
            .map(|(&i, column)| {
                let cell = record
                    .values
                    .get_mut(i)
                    .map(|v| std::mem::replace(v, Value::Null))
                    .with_context(|| tf!("缺少字段 {column}", "Column {column} is missing"))?;
                value(cell).with_context(|| {
                    tf!("第 {} 行 · {column}", "Row {} · {column}", rows.len() + 1)
                })
            })
            .collect::<Result<Vec<_>>>()?;
        content = content.saturating_add(row.iter().map(weight).sum());
        ensure!(content <= MAX_CONTENT, tr("表内容超过 512 MiB，请先拆分"));
        rows.push(row);
    }
    // A partial import would look complete, so damaged rows stop it.
    ensure!(
        source.skipped_rows() == 0,
        tf!(
            "表 {name} 有 {} 行损坏，请先在 Access 中压缩并修复数据库",
            "Table {name} has {} damaged rows. Compact and repair the database in Access first",
            source.skipped_rows()
        )
    );
    ensure!(
        !rows.is_empty(),
        tf!("表 {name} 没有数据行", "Table {name} has no data rows")
    );
    Ok(ImportData { columns, rows })
}

pub(super) fn read(path: &Path, settings: &mut FileSettings) -> Result<ImportData> {
    let mut reader = PageReader::open(path).map_err(explain)?;
    settings.sheets = table_names(&mut reader).map_err(explain)?;
    settings.sheets.sort();
    if let Some(name) = settings.options.sheet.as_deref() {
        ensure!(
            settings.sheets.iter().any(|s| s == name),
            tf!(
                "找不到 Access 表 {name}",
                "Access table {name} was not found"
            )
        );
        return table_data(&mut reader, name);
    }
    let mut error = None;
    for name in &settings.sheets {
        match table_data(&mut reader, name) {
            Ok(data) => {
                settings.options.sheet = Some(name.clone());
                return Ok(data);
            }
            Err(e) if error.is_none() => error = Some(e),
            Err(_) => {}
        }
    }
    Err(error.unwrap_or_else(|| anyhow!(tr("Access 数据库中没有用户表"))))
}

#[cfg(test)]
mod tests {
    use super::{
        super::{FileOptions, load_file},
        *,
    };

    #[test]
    fn test_should_convert_access_days_on_both_sides_of_the_epoch() -> Result<()> {
        assert_eq!(timestamp(0.)?.to_string(), "1899-12-30 00:00:00");
        assert_eq!(timestamp(46024.5)?.to_string(), "2026-01-02 12:00:00");
        assert_eq!(timestamp(-1.25)?.to_string(), "1899-12-29 06:00:00");
        assert!(timestamp(f64::NAN).is_err());
        assert!(timestamp(1e12).is_err());
        Ok(())
    }

    #[test]
    fn test_should_keep_exact_numbers_as_text() -> Result<()> {
        assert_eq!(
            value(Value::Money("922337203685477.5807".into()))?,
            DbValue::Text("922337203685477.5807".into())
        );
        assert_eq!(
            value(Value::Guid("{0F-1}".into()))?,
            DbValue::Text("0F-1".into())
        );
        Ok(())
    }

    /// Both files were written by Jackcess, not by the crate under test.
    #[test]
    #[expect(
        clippy::disallowed_types,
        reason = "the test prepares files synchronously"
    )]
    fn test_should_read_files_written_by_another_implementation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(include_bytes!(
            "../../tests/fixtures/access.zip"
        )))?;
        for name in ["sample.accdb", "sample.mdb"] {
            let path = dir.path().join(name);
            std::io::copy(
                &mut archive.by_name(name)?,
                &mut std::fs::File::create(&path)?,
            )?;
            let choose = |sheet: &str| FileOptions {
                sheet: Some(sheet.into()),
                ..Default::default()
            };
            let (data, settings) = load_file(&path, choose("产品"))?;
            assert_eq!(settings.sheets, ["Many Rows", "产品", "空表"]);
            assert_eq!(
                data.columns,
                [
                    "编号", "名称", "单价", "重量", "在售", "上架", "说明", "图片", "标识", "比率"
                ]
            );
            assert_eq!(
                data.rows[0],
                [
                    DbValue::Int(1),
                    DbValue::Text("茶壶 😀 'q'".into()),
                    DbValue::Text("922337203685477.5807".into()),
                    DbValue::Text("-0.000001".into()),
                    DbValue::Bool(true),
                    DbValue::DateTime("2026-01-02 03:04:05".into()),
                    DbValue::Text("长".repeat(5000)),
                    DbValue::Bytes(vec![0, 255, 16]),
                    DbValue::Text("01234567-89AB-CDEF-0123-456789ABCDEF".into()),
                    DbValue::Float(1.5),
                ]
            );
            assert_eq!(data.rows[1][1], DbValue::Null);
            assert_eq!(load_file(&path, choose("Many Rows"))?.0.rows.len(), 3000);
            assert!(load_file(&path, choose("空表")).is_err());
            assert!(load_file(&path, choose("missing")).is_err());
        }
        Ok(())
    }

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "the test prepares files synchronously"
    )]
    fn test_should_reject_a_file_that_is_not_access() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("fake.accdb");
        std::fs::write(&path, b"not a database")?;
        assert!(load_file(&path, FileOptions::default()).is_err());
        Ok(())
    }
}
