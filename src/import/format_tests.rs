use std::sync::Arc;

use tokio::fs;

use super::*;
use crate::{
    db::{Column, QueryResultSet},
    export::{ExcelStream, ExportStream, StreamFormat},
};

fn result(names: &[&str], rows: Vec<Vec<DbValue>>) -> QueryResultSet {
    QueryResultSet {
        columns: names.iter().map(|s| Column { name: (*s).into() }).collect(),
        rows: Arc::new(rows),
        affected_rows: 0,
    }
}
fn roundtrip(format: StreamFormat, data: &QueryResultSet) -> Result<ImportData> {
    let root = tempfile::tempdir()?;
    let path = root.path().join(format!("test.{}", format.extension()));
    let mut writer = ExportStream::create(format, DatabaseKind::Sqlite, "<chart>", path)?;
    let progress = std::sync::atomic::AtomicU64::new(0);
    for _ in 0..2 {
        writer.write_page_cancellable(data, None, Some(&progress))?
    }
    assert_eq!(
        progress.load(std::sync::atomic::Ordering::Relaxed),
        2 * data.rows.len() as u64
    );
    let path = writer.finish()?;
    Ok(load_file(&path, Default::default())?.0)
}
#[tokio::test]
async fn tsv_txt_quotes_nulls_and_encoding() -> Result<()> {
    let data = result(
        &["编号", "姓名"],
        vec![vec![
            DbValue::Text("003".into()),
            DbValue::Text("a\tb,\n\"c\"".into()),
        ]],
    );
    for format in [StreamFormat::Tsv, StreamFormat::Text] {
        let decoded = roundtrip(format, &data)?;
        assert_eq!(decoded.rows[0], data.rows[0]);
        assert_eq!(decoded.rows.len(), 2);
    }
    let root = tempfile::tempdir()?;
    let path = root.path().join("文件.TXT");
    let bytes = "\u{feff}说明\r\na|b\r\n中文|\r\n"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    fs::write(&path, bytes).await?;
    let (data, s) = load_file(
        &path,
        FileOptions {
            skip: 1,
            delimiter: Some(b'|'),
            empty_null: true,
            ..Default::default()
        },
    )?;
    assert_eq!(s.options.encoding, Some(TextEncoding::Utf16Le));
    assert_eq!(
        data.rows[0],
        vec![DbValue::Text("中文".into()), DbValue::Null]
    );
    fs::write(&path, "a;b\n1;\"2,3,4\"\n").await?;
    let (data, s) = load_file(
        &path,
        FileOptions {
            no_header: true,
            ..Default::default()
        },
    )?;
    assert_eq!(s.options.delimiter, Some(b';'));
    assert_eq!(data.columns, ["column_1", "column_2"]);
    assert_eq!(data.rows.len(), 2);
    Ok(())
}
#[test]
fn xml_round_trip_preserves_types_control_text_and_nulls() -> Result<()> {
    use DbValue::*;
    let data = result(
        &["一>二", "b", "c", "d", "e", "f", "g", "h", "i"],
        vec![vec![
            Int(i64::MAX),
            Bool(true),
            Null,
            Text(String::new()),
            Float(-3.5),
            DateTime("2026-12-01".into()),
            Json("{\"tags\":[1,2]}".into()),
            Bytes(vec![0, 1, 255]),
            Text("a\r\n<ok> & \0".into()),
        ]],
    );
    let decoded = roundtrip(StreamFormat::Xml, &data)?;
    assert_eq!(&decoded.columns[0], "一>二");
    assert_eq!(decoded.rows[0], data.rows[0]);
    assert_eq!(decoded.rows[1], data.rows[0]);
    let data = document::xml(
        r#"<dataset xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><row id="7"><name>A&amp;B</name><field name="x" xsi:nil="true"/></row><row><name>中文</name><age>8</age></row></dataset>"#,
    )?;
    assert_eq!(data.columns, ["id", "name", "x", "age"]);
    assert_eq!(
        data.rows[0],
        vec![Text("7".into()), Text("A&B".into()), Null, Null]
    );
    assert!(
        document::xml("<!DOCTYPE r [<!ENTITY hi 'unsafe'>]><r><row><x>&hi;</x></row></r>").is_err()
    );
    assert!(document::xml("<data><row><x>a</x><x>b</x></row></data>").is_err());
    Ok(())
}
#[test]
fn columnar_batch_and_dbf_roundtrip() -> Result<()> {
    use DbValue::*;
    let data = result(
        &["id", "flag", "单位", "data", "v"],
        vec![
            vec![
                Int(i64::MAX),
                Bool(true),
                Text("产品".into()),
                Bytes(vec![0, 1, 0xff]),
                Float(0.125),
            ],
            vec![Null, Null, Null, Null, Null],
        ],
    );
    let decoded = roundtrip(StreamFormat::Parquet, &data)?;
    assert_eq!(decoded.rows.len(), 4);
    assert_eq!(decoded.rows[2], data.rows[0]);
    assert_eq!(decoded.rows[3], data.rows[1]);
    assert!(
        infer_table(&DatabaseKind::Postgres, &decoded)?
            .sql("t")
            .contains("BYTEA")
    );
    let dbf = roundtrip(StreamFormat::Dbf, &data)?;
    assert_eq!(dbf.columns[2], "单位");
    assert_eq!(dbf.rows.len(), 4);
    assert_eq!(
        dbf.rows[0],
        vec![
            Text(i64::MAX.to_string()),
            Bool(true),
            Text("产品".into()),
            Text("0001ff".into()),
            Text("0.125".into())
        ]
    );
    assert_eq!(dbf.rows[1], data.rows[1]);
    Ok(())
}
#[test]
fn worksheet_selection_and_accurate_ids() -> Result<()> {
    use DbValue::*;
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("multi.xlsx");
    let mut book = rust_xlsxwriter::Workbook::new();
    book.add_worksheet().set_name("空表")?;
    book.add_worksheet()
        .set_name("工作表")?
        .write_string(0, 0, "X")?
        .write_boolean(1, 0, true)?;
    book.add_worksheet()
        .set_name("名单")?
        .write_string(0, 0, "Y")?
        .write_string(1, 0, "007")?;
    book.save(&path)?;
    let (first, mut settings) = load_file(&path, Default::default())?;
    assert_eq!(first.rows[0], [Bool(true)]);
    assert_eq!(settings.sheets, ["空表", "工作表", "名单"]);
    settings.options.sheet = Some("名单".into());
    let data = load_file(&path, settings.options)?.0;
    assert_eq!(data.columns, ["Y"]);
    assert_eq!(data.rows[0], [Text("007".into())]);
    let mut excel = ExcelStream::create("sheet", path.clone())?;
    let rows = result(
        &["id", "a", "b"],
        vec![vec![Int(1111222233334444), Null, Text("=1+1".into())]],
    );
    excel.write_page_cancellable(&rows, None, None)?;
    let data = load_file(&excel.finish()?, Default::default())?.0;
    assert_eq!(
        data.rows[0],
        [Text("1111222233334444".into()), Null, Text("=1+1".into())]
    );
    Ok(())
}
#[tokio::test]
async fn json_lines_union_and_document_export_escaping() -> Result<()> {
    let json = document::json("{\"id\":1}\n\n{\"payload\":[3,4]}\n", true)?;
    assert_eq!(
        json.rows[1],
        vec![DbValue::Null, DbValue::Json("[3,4]".into())]
    );
    assert!(format!("{:#}", document::json("\n?\n", true).err().unwrap()).contains("第 2 行"));
    let temp = tempfile::tempdir()?;
    let rows = result(
        &["<b>"],
        vec![vec![DbValue::Text(
            "<script>alert(7)</script>|[link](a)".into(),
        )]],
    );
    for format in [StreamFormat::Html, StreamFormat::Markdown] {
        let mut out = ExportStream::create(
            format,
            DatabaseKind::Sqlite,
            "<title>",
            temp.path().join(format.extension()),
        )?;
        out.write_page_cancellable(&rows, None, None)?;
        let text = fs::read_to_string(out.finish()?).await?;
        assert!(!text.contains("<script>") && text.contains("&lt;script&gt;"));
        if format == StreamFormat::Markdown {
            assert!(text.contains("\\|\\[link\\]"))
        }
    }
    Ok(())
}
#[tokio::test]
async fn partial_binary_exports_never_publish() -> Result<()> {
    let root = tempfile::tempdir()?;
    for format in [StreamFormat::Parquet, StreamFormat::Dbf] {
        let path = root.path().join(format.extension());
        fs::write(&path, "previous").await?;
        let mut out = ExportStream::create(format, DatabaseKind::Sqlite, "test", path.clone())?;
        out.write_page_cancellable(&result(&["x"], vec![vec![DbValue::Int(11)]]), None, None)?;
        assert!(
            out.write_page_cancellable(
                &result(&["x"], vec![vec![DbValue::Text("x".repeat(300))]]),
                None,
                None
            )
            .is_err()
        );
        drop(out);
        assert_eq!(fs::read_to_string(path).await?, "previous");
    }
    Ok(())
}

#[test]
fn test_should_keep_html_data_distinct_from_markup_and_nulls() -> Result<()> {
    let data = result(
        &["备注", "缺失", "字面值", "空串"],
        vec![vec![
            DbValue::Text("  <script> & 中文\n🙂  ".into()),
            DbValue::Null,
            DbValue::Text("NULL".into()),
            DbValue::Text("".into()),
        ]],
    );
    let decoded = roundtrip(StreamFormat::Html, &data)?;
    assert_eq!(decoded.columns, ["备注", "缺失", "字面值", "空串"]);
    assert_eq!(decoded.rows.len(), 2);
    assert_eq!(decoded.rows[1], data.rows[0]);
    Ok(())
}

#[tokio::test]
async fn test_should_select_html_tables_expand_spans_and_ignore_inert_content() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("报表.HTM");
    fs::write(
        &path,
        r#"
        <script>const x="<table><tr><td>fake</table>";</script>
        <template><table><tr><td>inert</table></template>
        <table id="meta"><tr><td>report generated</table>
        <TABLE><caption>收入 &amp; 支出</caption>
        <thead><tr><th>区域<th>Q1<th>Q2</thead>
        <tr><td rowspan='2'> 华 <b>南</b><style>.abc{}</style>
            <td colspan="2">A&amp;B<br>C&#x1f600;
        <tr><td>1<table><tr><td>inner</table><td>2</TABLE>
        <table id="end"><tr><th>文本<th>编号<tr><td><td>045</table>
    "#,
    )
    .await?;
    let (data, file) = load_file(&path, FileOptions::default())?;
    assert_eq!(
        file.sheets,
        ["表 1 · meta", "表 2 · 收入 & 支出", "表 3 · end"]
    );
    assert_eq!(file.options.sheet.as_deref(), Some("表 2 · 收入 & 支出"));
    assert_eq!(data.columns, ["区域", "Q1", "Q2"]);
    let header = DbValue::Text("华 南".into());
    let value = DbValue::Text("A&B\nC😀".into());
    assert_eq!(data.rows[0], [header.clone(), value.clone(), value]);
    assert_eq!(
        data.rows[1],
        [header, DbValue::Text("1".into()), DbValue::Text("2".into())]
    );
    let (other, _) = load_file(
        &path,
        FileOptions {
            sheet: Some(file.sheets[2].clone()),
            empty_null: true,
            ..file.options
        },
    )?;
    assert_eq!(other.columns, ["文本", "编号"]);
    assert_eq!(other.rows[0], [DbValue::Null, DbValue::Text("045".into())]);
    Ok(())
}

#[tokio::test]
async fn test_should_reject_unsafe_html_expansion_and_missing_tables() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("input.html");
    for (text, reason) in [
        ("<table><tr><td rowspan=999999999999>bad</table>", "rowspan"),
        ("<table><tr><td rowspan=2>bad</table>", "末行"),
        (
            "<table><tr><td>x<td rowspan=2>y<tr><td colspan=2>z</table>",
            "重叠",
        ),
        (
            "<table><tr><td colspan=16384>xxxxxxxx</table><script>ignored</script>",
            "",
        ),
        (
            "<script>const text='<table><tr><td>not data</table>';</script>",
            "未找到",
        ),
    ] {
        fs::write(&path, text).await?;
        let loaded = load_file(&path, Default::default());
        if reason.is_empty() {
            assert_eq!(loaded?.0.columns.len(), 16384);
        } else {
            let error = loaded.err().context("invalid HTML should fail")?;
            assert!(format!("{error:#}").contains(reason), "{error:#}");
        }
    }
    let body = format!("<table><tr><td colspan=16384>{}</table>", "x".repeat(8193));
    fs::write(&path, body).await?;
    let error = load_file(&path, Default::default())
        .err()
        .context("expansion should fail")?;
    assert!(error.to_string().contains("128 MiB"));
    Ok(())
}

#[test]
fn test_should_not_misidentify_utf8_samples_split_inside_a_code_point() {
    let bytes = "中文预览".as_bytes();
    for len in 1..=bytes.len() {
        assert_eq!(
            TextEncoding::detect(&bytes[..len], true),
            TextEncoding::Utf8
        );
    }
    assert_eq!(TextEncoding::detect(&[0xaa, 0xee], true), TextEncoding::Gbk);
}

#[tokio::test]
async fn test_should_only_apply_null_tokens_to_data_not_column_names() -> Result<()> {
    let root = tempfile::tempdir()?;
    for (name, body) in [
        ("data.fwf", "NULLid\nNULL01"),
        (
            "data.htm",
            "<table><tr><th rowspan=2>NULL<th>id<tr><td>01</table>",
        ),
        ("data.csv", "NULL,id\nNULL,01"),
    ] {
        let path = root.path().join(name);
        fs::write(&path, body).await?;
        let options = FileOptions {
            null_text: Some("NULL".into()),
            fixed_widths: if name.ends_with("fwf") {
                Some("4,2".parse()?)
            } else {
                None
            },
            ..Default::default()
        };
        let (data, _) = load_file(&path, options)?;
        assert_eq!(data.columns, ["NULL", "id"]);
        assert_eq!(data.rows, [vec![DbValue::Null, DbValue::Text("01".into())]]);
    }
    Ok(())
}
