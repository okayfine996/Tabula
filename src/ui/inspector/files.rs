//! Typed cell files bypass the text editor and its SQL NULL sentinel. Bytes
//! stay bytes even if the entire file happens to be valid JSON or UTF-8.
use anyhow::{Result, ensure};

use super::*;
use crate::{
    db::schema::TableColumn,
    i18n::{tf, tr},
    local_file::read_limited,
};

pub(super) const MAX_SIZE: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Format {
    Bytes,
    Utf8,
    Json,
}

impl Format {
    pub(super) fn detect(
        kind: &DatabaseKind,
        field: &TableColumn,
        value: &DbValue,
    ) -> Option<Self> {
        if import::is_non_importable_column(kind, field) {
            return None;
        }
        // Only the stored value tells what a column without a fixed type holds.
        let data = kind.engine().data();
        let free = data.is_some_and(|data| !data.rules().reads.enforces_types);
        let ty = field.data_type.trim().to_ascii_lowercase();
        let base = ty.split(['(', ' ']).next().unwrap_or("");
        match base {
            "blob" | "bytea" | "binary" | "varbinary" | "image" | "tinyblob" | "mediumblob"
            | "longblob" => Some(Self::Bytes),
            "json" | "jsonb" => Some(Self::Json),
            "text" | "char" | "character" | "varchar" | "nvarchar" | "nchar" | "ntext"
            | "longtext" | "clob" | "mediumtext" | "tinytext" | "citext" | "xml" => {
                Some(Self::Utf8)
            }
            _ if free => match value {
                DbValue::Bytes(_) => Some(Self::Bytes),
                DbValue::Json(_) => Some(Self::Json),
                DbValue::Text(_) if ty.is_empty() => Some(Self::Utf8),
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Bytes => tr("载入文件为二进制"),
            Self::Utf8 => tr("载入 UTF-8 文本"),
            Self::Json => tr("载入 JSON 文件"),
        }
    }

    fn parse(self, bytes: Vec<u8>, kind: &DatabaseKind, field: &TableColumn) -> Result<DbValue> {
        self.decode(bytes, kind, field, true)
    }

    pub(super) fn decode(
        self,
        bytes: Vec<u8>,
        kind: &DatabaseKind,
        field: &TableColumn,
        strip_bom: bool,
    ) -> Result<DbValue> {
        let data = kind.engine().data();
        ensure!(
            bytes.len() as u64 <= MAX_SIZE,
            tr("单元格文件不能超过 16 MiB")
        );
        if self == Self::Bytes {
            let ty = field.data_type.to_ascii_lowercase();
            let limit = data.and_then(|data| data.max_bytes(&ty));
            if let Some(max) = limit {
                ensure!(
                    bytes.len() <= max,
                    tf!(
                        "{} 最多容纳 {max} 字节，文件有 {} 字节",
                        "{} holds at most {max} bytes, but the file has {} bytes",
                        field.name,
                        bytes.len()
                    )
                );
            }
            return Ok(DbValue::Bytes(bytes));
        }
        let mut text =
            String::from_utf8(bytes).context(tr("该字段需要 UTF-8 文本，请检查文件编码"))?;
        if strip_bom && text.starts_with('\u{feff}') {
            text.remove(0);
        }
        if data.is_some_and(|data| !data.rules().text_holds_nul) {
            ensure!(!text.contains('\0'), tr("文本包含零字节，请选择二进制字段"));
        }
        if self == Self::Json {
            serde_json::from_str::<serde_json::Value>(&text).context(tr("文件不是有效的 JSON"))?;
            return Ok(DbValue::Json(text));
        }
        Ok(DbValue::Text(text))
    }

    fn load(self, path: &Path, kind: &DatabaseKind, field: &TableColumn) -> Result<DbValue> {
        let bytes =
            read_limited(path, MAX_SIZE).context(tr("单元格文件须是 16 MiB 以内的普通文件"))?;
        self.parse(bytes, kind, field)
    }
}

impl Workspace {
    pub(super) fn choose_cell_file(&mut self, revision: u64, cx: &mut Context<Self>) {
        let Some((active, field, format)) = self.file_target(revision) else {
            return;
        };
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(format.label().into()),
        });
        let runtime = self.runtime.clone();
        let kind = active.config.kind.clone();
        cx.spawn(async move |this, cx| {
            let result = async {
                let Some(path) = receiver.await??.and_then(|v| v.into_iter().next()) else {
                    return Ok(None);
                };
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                let value = runtime
                    .run_blocking(move || format.load(&path, &kind, &field))
                    .await?;
                Ok::<_, anyhow::Error>(Some((value, name)))
            }
            .await;
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok(None) => return,
                    Err(error) => {
                        *s.notice.lock() = tf!(
                            "无法载入单元格文件 · {error}",
                            "Cannot load the cell file · {error}",
                            error = error_text(&error)
                        )
                    }
                    Ok(Some((value, name))) => {
                        s.apply_cell_file(revision, &active, value, &name, cx)
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn file_target(&self, revision: u64) -> Option<(Active, TableColumn, Format)> {
        if !self.grid_query
            || self.grid_is_read_only()
            || self.session.is_running
            || self.is_importing
            || self.selection_revision != revision
            || self.editing_cell.is_some()
            || self.has_overlay()
        {
            return None;
        }
        let active = self.session.active.as_ref()?;
        let cell = self.selected_cell.as_ref()?;
        if self.staged_row_deletions.contains_key(&cell.row) {
            return None;
        }
        let name = cell.columns.get(cell.col)?;
        let field = self
            .schema
            .lock()
            .as_ref()?
            .columns
            .iter()
            .find(|field| field.name == *name)?
            .clone();
        let format = Format::detect(
            &active.config.kind,
            &field,
            cell.values.values().get(cell.col)?,
        )?;
        Some((active.clone(), field, format))
    }

    fn apply_cell_file(
        &mut self,
        revision: u64,
        origin: &Active,
        value: DbValue,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        if self
            .file_target(revision)
            .is_none_or(|(active, _, _)| !Arc::ptr_eq(&active.driver, &origin.driver))
        {
            *self.notice.lock() = tr("单元格已切换或不可编辑，未载入文件").into();
            return;
        }
        if let Some(cell) = self.selected_cell.clone() {
            self.stage_typed_cell(cell, value, cx);
            if self.selection_revision != revision {
                *self.notice.lock() = tf!(
                    "已暂存 {name}，请预览后提交",
                    "{name} staged. Preview before you commit"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Result;

    use super::{super::write_cell, DatabaseKind as Db, DbValue, Format, MAX_SIZE, TableColumn};
    use crate::{
        db::PageQueryRequest,
        studio::{Source, checks::named},
    };

    fn field(ty: &str) -> TableColumn {
        TableColumn {
            name: "value".into(),
            data_type: ty.into(),
            nullable: true,
            default_value: None,
            primary_key: false,
            extra: String::new(),
            comment: None,
        }
    }

    #[test]
    fn typed_files_preserve_null_literals_and_validate_the_encoding() -> Result<()> {
        let text = field("character varying(64)");
        let json = field("JSONB");
        assert_eq!(
            Format::detect(&Db::Postgres, &text, &DbValue::Null),
            Some(Format::Utf8)
        );
        assert_eq!(
            Format::detect(&Db::Postgres, &json, &DbValue::Null),
            Some(Format::Json)
        );
        assert_eq!(
            Format::detect(&Db::Sqlite, &field("INTEGER"), &DbValue::Null),
            None
        );
        let load = |s: &[u8]| Format::Utf8.parse(s.to_vec(), &Db::Postgres, &text);
        assert_eq!(
            load("\u{feff}NULL".as_bytes())?,
            DbValue::Text("NULL".into())
        );
        assert_eq!(load(b"")?, DbValue::Text(String::new()));
        assert!(load(&[0xfe, 0x01]).is_err());
        assert!(load(b"abc\0xyz").is_err());
        let parse = |s: &str| Format::Json.parse(s.as_bytes().to_vec(), &Db::Postgres, &json);
        assert_eq!(parse("null")?, DbValue::Json("null".into()));
        let precise = r#"{"n": 9876543210123456789.123456789, "k": "有空格 "}"#;
        assert_eq!(parse(precise)?, DbValue::Json(precise.into()));
        for bad in ["NULL", "[", "[0,]", "1 2", r#""\udc00""#] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn binary_files_are_bounded_and_never_decoded_as_text() -> Result<()> {
        let home = tempfile::tempdir()?;
        let path = home.path().join("binary");
        let data = b"\xef\xbb\xbf\x00\x01\xffNULL";
        tokio::fs::write(&path, data).await?;
        let load = |ty| Format::Bytes.load(&path, &Db::Mysql, &field(ty));
        assert_eq!(load("tinyblob")?, DbValue::Bytes(data.to_vec()));
        assert!(load("varbinary(4)").is_err());
        assert!(load("binary(2)").is_err());
        tokio::fs::File::create(&path).await?.set_len(256).await?;
        assert!(load("TINYBLOB").is_err());
        tokio::fs::File::create(&path)
            .await?
            .set_len(MAX_SIZE + 1)
            .await?;
        assert!(load("LONGBLOB").is_err());
        assert!(
            Format::Bytes
                .load(home.path(), &Db::Postgres, &field("bytea"))
                .is_err()
        );
        Ok(())
    }

    async fn file_roundtrip(db: Source) -> Result<()> {
        let (blob, json) = match db.kind {
            Db::Sqlite => ("BLOB", "JSON"),
            Db::Postgres => ("BYTEA", "JSONB"),
            Db::Mysql | Db::MariaDb => ("LONGBLOB", "JSON"),
            Db::Oracle => ("BLOB", "JSON"),
            Db::SqlServer => ("VARBINARY(MAX)", "NVARCHAR(MAX)"),
            _ => anyhow::bail!("unexpected driver"),
        };
        let name = "qa_cell_files";
        db.driver
            .execute_sql(&named(
                &db.kind,
                &format!(
                    "CREATE TABLE {name}(id INT PRIMARY KEY,payload {blob},note TEXT,document \
                     {json});INSERT INTO {name}(id) VALUES(1);"
                ),
            ))
            .await?;
        let schema = db.schema(name).await?;
        let page = PageQueryRequest {
            table: name.into(),
            schema: Some(db.namespace.clone()),
            limit: 2,
            offset: 0,
            order_by: vec![("id".into(), false)],
            where_clause: None,
        };
        let home = tempfile::tempdir()?;
        let path = home.path().join("file");
        let doc = r#"{"test": false, "row": [1, "汉字"]}"#;
        for (data, text) in [
            ((0..8195).map(|v| v as u8).collect::<Vec<_>>(), "NULL"),
            (doc.as_bytes().to_vec(), "  台北\nNULL\r\n"),
            (Vec::new(), ""),
        ] {
            let before = db.driver.query_page(page.clone()).await?;
            let columns = before
                .columns
                .iter()
                .map(|c| c.name.clone())
                .collect::<Vec<_>>();
            let mut values = before.rows[0].clone();
            for (index, bytes) in [
                (1, data.as_slice()),
                (2, text.as_bytes()),
                (3, doc.as_bytes()),
            ] {
                let field = &schema.columns[index];
                let format =
                    Format::detect(&db.kind, field, &values[index]).expect("known file type");
                tokio::fs::write(&path, bytes).await?;
                values[index] = format.load(&path, &db.kind, field)?;
            }
            let update = crate::import::build_update_row_statement(
                &db.kind,
                name,
                &columns,
                &before.rows[0],
                &values,
                &schema,
            )?;
            assert_eq!(db.driver.execute_transaction(&[update]).await?, 1);
            let after = db.driver.query_page(page.clone()).await?;
            let row = &after.rows[0];
            assert_eq!(row[1], DbValue::Bytes(data.clone()));
            write_cell(&path, &row[1])?;
            assert_eq!(tokio::fs::read(&path).await?, data);
            assert_eq!(row[2], DbValue::Text(text.into()));
            let json = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
            assert_eq!(json(&row[3].display()), json(doc));
        }
        db.driver
            .execute_sql(&named(&db.kind, "DROP TABLE qa_cell_files"))
            .await?;
        Ok(())
    }

    #[tokio::test]
    async fn sqlite_cell_files_roundtrip() -> Result<()> {
        file_roundtrip(Source {
            kind: Db::Sqlite,
            namespace: "main".into(),
            driver: std::sync::Arc::new(crate::engine::sqlite::driver::SqliteDriver::open(
                ":memory:",
            )?),
        })
        .await
    }

    #[tokio::test]
    #[ignore = "isolated PostgreSQL, MySQL or MariaDB container only"]
    async fn live_cell_files_roundtrip() -> Result<()> {
        file_roundtrip(crate::studio::checks::scratch("TABULA_TEST_STUDIO_URI").await?).await
    }
}
