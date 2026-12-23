//! Reusable, local file settings. No connection identifiers, paths, sample
//! data, passwords or conflict policies are stored in the preset library.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::OnceLock,
};

use anyhow::{Context, Result, ensure};
use directories::ProjectDirs;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::connection::DatabaseKind;
use crate::{
    db::schema::TableSchema,
    export::CsvOptions,
    i18n::{tf, tr},
    import::{FileOptions, Format, TextEncoding, is_generated_column},
    local_file::{MIB, read_text, write_limited},
};

const MAX_PROFILES: usize = 64;
static WRITES: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Binding {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Profile {
    pub format: Format,
    pub options: FileOptions,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mapping: Vec<Binding>,
    #[serde(default)]
    pub bom: bool,
    #[serde(default)]
    pub crlf: bool,
}

impl Profile {
    pub fn validate(&self) -> Result<()> {
        self.options.validate(self.format)?;
        ensure!(self.format != Format::Odbc, tr("ODBC 来源不支持文件预设"));
        ensure!(
            self.mapping.len() <= 4096,
            tr("文件预设最多保存 4096 个字段")
        );
        let mut used = BTreeSet::new();
        for field in &self.mapping {
            ensure!(
                field.source.len() <= 1024 && !field.source.contains('\0'),
                tr("导入列名无效")
            );
            if let Some(name) = &field.target {
                ensure!(
                    !name.is_empty() && name.len() <= 1024 && !name.contains('\0'),
                    tr("目标列名无效")
                );
                ensure!(used.insert(name), tr("预设包含重复的目标列"));
            }
        }
        Ok(())
    }

    pub fn exportable(&self) -> bool {
        self.format == Format::Delimited
            && self.options.fixed_widths.is_none()
            && matches!(self.options.encoding, None | Some(TextEncoding::Utf8))
            && self.options.delimiter.is_some()
    }

    pub fn csv(&self) -> Result<CsvOptions> {
        self.validate()?;
        ensure!(self.exportable(), tr("导出预设需要 UTF-8 与明确的分隔符"));
        let options = &self.options;
        Ok(CsvOptions {
            delimiter: options.delimiter.context(tr("请选择分隔符"))?,
            quote: options.quote.unwrap_or(b'"'),
            no_header: options.no_header,
            null_text: if options.empty_null {
                String::new()
            } else {
                options
                    .null_text
                    .clone()
                    .unwrap_or_else(|| "NULL".to_owned())
            },
            utf8_bom: self.bom,
            crlf: self.crlf,
        })
    }

    pub fn checked_mapping(
        &self,
        source: &[String],
        kind: &DatabaseKind,
        schema: &TableSchema,
    ) -> Result<Vec<Option<String>>> {
        self.validate()?;
        ensure!(
            self.mapping.iter().map(|b| &b.source).eq(source),
            tr("预设与当前文件的列名或顺序不同，请关闭「套用字段映射」后重试")
        );
        let writable = schema
            .columns
            .iter()
            .filter(|c| !is_generated_column(kind, c))
            .map(|c| c.name.as_str())
            .collect::<BTreeSet<_>>();
        self.mapping
            .iter()
            .map(|b| {
                if let Some(dest) = b.target.as_deref() {
                    ensure!(
                        writable.contains(dest),
                        tf!(
                            "目标字段「{dest}」不存在或不可写，请关闭「套用字段映射」后重试",
                            "Target column \"{dest}\" does not exist or is read-only. Turn off \
                             Apply column mapping and try again"
                        )
                    );
                }
                Ok(b.target.clone())
            })
            .collect()
    }
}

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Library {
    pub profiles: BTreeMap<String, Profile>,
}

fn path() -> Result<PathBuf> {
    Ok(ProjectDirs::from("dev", "Tabula", "Tabula")
        .context(tr("找不到配置目录"))?
        .config_dir()
        .join("file-profiles.toml"))
}

fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.trim() == name
            && name.len() <= 96
            && !name.contains(char::is_control),
        tr("预设名称应为 1 至 96 字节的单行文本")
    );
    Ok(())
}

impl Library {
    pub fn load() -> Result<Self> {
        Self::read(&path()?)
    }

    fn read(path: &Path) -> Result<Self> {
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let library: Self = toml::from_str(&read_text(path, 2 * MIB)?)
            .context(tr("无法读取文件预设，原文件已保留"))?;
        ensure!(library.profiles.len() <= MAX_PROFILES, tr("文件预设过多"));
        for (name, profile) in &library.profiles {
            validate_name(name)?;
            profile.validate()?;
        }
        Ok(library)
    }

    pub fn save(name: &str, previous: Option<&Profile>, next: Option<Profile>) -> Result<Self> {
        Self::change(&path()?, name, previous, next)
    }

    fn change(
        path: &Path,
        name: &str,
        previous: Option<&Profile>,
        next: Option<Profile>,
    ) -> Result<Self> {
        validate_name(name)?;
        let _guard = WRITES.get_or_init(|| Mutex::new(())).lock();
        let mut library = Self::read(path)?;
        ensure!(
            library.profiles.get(name) == previous,
            tr("此预设已在其他窗口更改，请重新打开")
        );
        if let Some(profile) = next {
            profile.validate()?;
            library.profiles.insert(name.into(), profile);
            ensure!(
                library.profiles.len() <= MAX_PROFILES,
                tf!(
                    "最多保存 {MAX_PROFILES} 个文件预设",
                    "At most {MAX_PROFILES} file presets can be saved"
                )
            );
        } else {
            library
                .profiles
                .remove(name)
                .context(tr("未找到要移除的预设"))?;
        }
        write_limited(path, toml::to_string_pretty(&library)?.as_bytes(), 2 * MIB)?;
        Ok(library)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{
        db::{Column, QueryResultSet, schema::TableColumn, value::DbValue},
        export::{ExportStream, StreamFormat},
        import::load_file,
        local_file::read_limited,
    };

    fn sample() -> Profile {
        Profile {
            format: Format::Delimited,
            options: FileOptions {
                delimiter: Some(b';'),
                quote: Some(b'\''),
                null_text: Some("\\N".to_string()),
                ..Default::default()
            },
            mapping: vec![
                Binding {
                    source: "商品".into(),
                    target: Some("title".into()),
                },
                Binding {
                    source: "数量".into(),
                    target: None,
                },
            ],
            bom: true,
            crlf: true,
        }
    }

    #[test]
    fn test_should_reject_lost_profile_updates_and_invalid_settings() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("presets.toml");
        let name = "发票导入";
        let first = sample();
        Library::change(&path, name, None, Some(first.clone()))?;
        assert_eq!(Library::read(&path)?.profiles.get(name), Some(&first));
        assert!(Library::change(&path, name, None, Some(first.clone())).is_err());
        let mut second = first.clone();
        second.options.fixed_widths = Some("8,2,*".parse()?);
        assert!(Library::change(&path, name, Some(&first), Some(second.clone())).is_err());
        second.options.delimiter = None;
        Library::change(&path, name, Some(&first), Some(second.clone()))?;
        assert!(Library::change(&path, name, Some(&first), None).is_err());
        assert_eq!(Library::read(&path)?.profiles.get(name), Some(&second));
        assert!(
            Library::change(&path, name, Some(&second), None)?
                .profiles
                .is_empty()
        );
        assert!(Library::change(&path, "\ninvalid", None, Some(first)).is_err());
        Ok(())
    }

    #[test]
    fn test_should_only_apply_saved_mapping_to_matching_writable_columns() -> Result<()> {
        let profile = sample();
        let kind = DatabaseKind::Postgres;
        let mut schema = TableSchema {
            name: "sale".into(),
            columns: vec![TableColumn {
                name: "title".into(),
                data_type: "text".into(),
                nullable: false,
                default_value: None,
                primary_key: false,
                extra: String::new(),
                comment: None,
            }],
            indexes: vec![],
            foreign_keys: vec![],
            ddl: String::new(),
        };
        let mut source = ["商品".into(), "数量".into()];
        assert_eq!(
            profile.checked_mapping(&source, &kind, &schema)?,
            vec![Some("title".into()), None]
        );
        source.reverse();
        assert!(profile.checked_mapping(&source, &kind, &schema).is_err());
        source.reverse();
        schema.columns[0].extra = "generated always as identity".into();
        assert!(profile.checked_mapping(&source, &kind, &schema).is_err());
        schema.columns.clear();
        assert!(profile.checked_mapping(&source, &kind, &schema).is_err());
        Ok(())
    }

    #[test]
    fn test_should_write_one_bom_and_header_for_multiple_export_pages() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let profile = sample();
        let mut stream = ExportStream::with_options(
            StreamFormat::Csv,
            DatabaseKind::Sqlite,
            "test",
            dir.path().join("export.csv"),
            Some(profile.csv()?),
        )?;
        let result = QueryResultSet {
            columns: vec![
                Column {
                    name: "商品".into(),
                },
                Column {
                    name: "数量".into(),
                },
            ],
            rows: Arc::new(vec![vec![
                DbValue::Text("O'Brien;包".into()),
                DbValue::Null,
            ]]),
            affected_rows: 0,
        };
        for _ in 0..2 {
            stream.write_page_cancellable(&result, None, None)?;
        }
        let path = stream.finish()?;
        let text = String::from_utf8(read_limited(&path, 1024)?)?;
        assert_eq!(
            text,
            "\u{feff}商品;数量\r\n'O''Brien;包';\\N\r\n'O''Brien;包';\\N\r\n"
        );
        let (data, _) = load_file(&path, profile.options)?;
        assert_eq!(data.rows.len(), 2);
        assert_eq!(data.rows[1], result.rows[0]);
        Ok(())
    }
}
