//! `BACKUP` and `RESTORE`.
use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;

use super::dialect::RULES;
use crate::{
    db::value::DbValue,
    engine::{BackupRules, ServerBackup},
    i18n::{tf, tr},
    studio::{
        Source,
        server_backup::{
            Action, LogicalFile, MAX_PATH, Options, Places, checked, join, unsupported,
        },
    },
};

pub(super) struct Backup;

static BACKUP: BackupRules = BackupRules {
    actions: &[
        Action::Full,
        Action::Differential,
        Action::Log,
        Action::Verify,
        Action::Restore,
    ],
    extension: "bak",
    directory_objects: false,
};

#[async_trait]
impl ServerBackup for Backup {
    fn rules(&self) -> &'static BackupRules {
        &BACKUP
    }

    async fn places(&self, db: &Source) -> Result<Places> {
        let rows = db
            .rows(
                "SELECT CONVERT(NVARCHAR(512), SERVERPROPERTY('InstanceDefaultBackupPath')), \
                 CONVERT(NVARCHAR(512), SERVERPROPERTY('InstanceDefaultDataPath')), \
                 CONVERT(NVARCHAR(512), SERVERPROPERTY('InstanceDefaultLogPath'))",
            )
            .await?;
        let row = rows.rows.first().context(tr("服务器没有返回默认路径"))?;
        let text = |index: usize| {
            row.get(index)
                .filter(|value| **value != DbValue::Null)
                .map(|value| value.display())
                .unwrap_or_default()
        };
        Ok(Places {
            backups: Some(text(0))
                .filter(|p| !p.is_empty())
                .into_iter()
                .collect(),
            data: text(1),
            logs: text(2),
            schema: String::new(),
        })
    }

    async fn files(&self, db: &Source, path: &str) -> Result<Vec<LogicalFile>> {
        let path = checked(tr("备份文件"), path, MAX_PATH)?;
        let set = db
            .rows(&format!(
                "RESTORE FILELISTONLY FROM DISK = {}",
                RULES.string(path)
            ))
            .await?;
        let column = |name: &str| {
            set.columns
                .iter()
                .position(|c| c.name.eq_ignore_ascii_case(name))
                .with_context(|| tf!("备份清单缺少 {name}", "The backup contents lack {name}"))
        };
        let (name, kind) = (column("LogicalName")?, column("Type")?);
        set.rows
            .iter()
            .map(|row| {
                let text = |index: usize| {
                    row.get(index)
                        .map(|value| value.display())
                        .context(tr("备份清单不完整"))
                };
                let kind = text(kind)?;
                ensure!(
                    matches!(kind.trim(), "D" | "L"),
                    tr("备份包含 FILESTREAM 或全文目录，请使用服务器工具还原")
                );
                Ok(LogicalFile {
                    name: text(name)?,
                    log: kind.trim() == "L",
                })
            })
            .collect()
    }

    fn command(&self, options: &Options, db: &Source) -> Result<(String, &'static str)> {
        match options.action {
            Action::Full | Action::Differential | Action::Log => backup(options, db),
            Action::Verify => Ok((
                format!(
                    "RESTORE HEADERONLY FROM DISK = {path};\nRESTORE VERIFYONLY FROM DISK = \
                     {path} WITH CHECKSUM;",
                    path = RULES.string(checked(tr("备份文件"), &options.file, MAX_PATH)?)
                ),
                tr("列出文件中的备份集，并检查能否完整读取。不会还原数据。"),
            )),
            Action::Restore => restore(options),
            Action::Export | Action::Import | Action::Progress => {
                bail!(unsupported(options.action))
            }
        }
    }
}

fn backup(options: &Options, db: &Source) -> Result<(String, &'static str)> {
    let path = RULES.string(checked(tr("备份文件"), &options.file, MAX_PATH)?);
    let name = RULES.quote(checked(tr("数据库名称"), &db.namespace, 128)?);
    let mut with = vec!["CHECKSUM", "NOINIT", "STATS = 10"];
    let (what, hint) = match options.action {
        Action::Log => (
            "LOG",
            tr("备份事务日志。数据库需要使用完整恢复模式，并且已有完整备份。"),
        ),
        Action::Differential => {
            with.insert(0, "DIFFERENTIAL");
            (
                "DATABASE",
                tr("只保存上次完整备份之后的变化。还原时两份文件都需要。"),
            )
        }
        _ => (
            "DATABASE",
            tr("文件保存在数据库服务器上。已有文件会追加备份集。"),
        ),
    };
    if options.copy_only && options.action != Action::Differential {
        with.insert(0, "COPY_ONLY");
    }
    Ok((
        format!(
            "BACKUP {what} {name}\nTO DISK = {path}\nWITH {};",
            with.join(", ")
        ),
        hint,
    ))
}

fn restore(options: &Options) -> Result<(String, &'static str)> {
    let path = RULES.string(checked(tr("备份文件"), &options.file, MAX_PATH)?);
    let target = checked(tr("新数据库名称"), &options.target, 128)?;
    ensure!(
        target
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ' ')),
        tr("新数据库名称只能包含文字、数字、空格、- 和 _")
    );
    ensure!(!options.files.is_empty(), tr("请先读取备份文件清单"));
    ensure!(
        !options.places.data.is_empty() && !options.places.logs.is_empty(),
        tr("服务器没有返回默认数据路径")
    );
    let mut with = Vec::new();
    for (index, file) in options.files.iter().enumerate() {
        let (folder, extension) = match (file.log, index) {
            (true, _) => (&options.places.logs, "ldf"),
            (false, 0) => (&options.places.data, "mdf"),
            (false, _) => (&options.places.data, "ndf"),
        };
        let place = join(folder, &format!("{target}_{index}.{extension}"));
        with.push(format!(
            "MOVE {} TO {}",
            RULES.string(&file.name),
            RULES.string(&place)
        ));
    }
    with.push("CHECKSUM".into());
    with.push(
        if options.more_follows {
            "NORECOVERY"
        } else {
            "RECOVERY"
        }
        .into(),
    );
    with.push("STATS = 10".into());
    Ok((
        format!(
            "RESTORE DATABASE {}\nFROM DISK = {path}\nWITH {};",
            RULES.quote(target),
            with.join(",\n     ")
        ),
        tr("使用新的数据文件还原。同名数据库已存在时，服务器会拒绝执行。"),
    ))
}
