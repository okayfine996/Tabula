//! Data Pump through `DBMS_DATAPUMP`.
use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;

use super::dialect::RULES;
use crate::{
    engine::{BackupRules, ServerBackup},
    i18n::{tf, tr},
    studio::{
        Source,
        server_backup::{
            Action, Content, Existing, MAX_TABLES, Options, Places, checked, unsupported,
        },
    },
};

pub(super) struct Backup;

static BACKUP: BackupRules = BackupRules {
    actions: &[Action::Export, Action::Import, Action::Progress],
    extension: "dmp",
    directory_objects: true,
};

#[async_trait]
impl ServerBackup for Backup {
    fn rules(&self) -> &'static BackupRules {
        &BACKUP
    }

    async fn places(&self, db: &Source) -> Result<Places> {
        let rows = db
            .rows("SELECT DIRECTORY_NAME FROM ALL_DIRECTORIES ORDER BY DIRECTORY_NAME")
            .await?;
        let schema = db
            .rows("SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM DUAL")
            .await?;
        Ok(Places {
            schema: schema
                .rows
                .first()
                .and_then(|row| row.first())
                .map(|value| value.display())
                .context(tr("服务器没有返回当前模式"))?,
            backups: rows
                .rows
                .iter()
                .filter_map(|row| row.first())
                .map(|value| value.display())
                .collect(),
            ..Places::default()
        })
    }

    fn command(&self, options: &Options, db: &Source) -> Result<(String, &'static str)> {
        match options.action {
            Action::Export | Action::Import => pump(options, db),
            Action::Progress => Ok((
                "SELECT job_name, operation, job_mode, state, attached_sessions\nFROM \
                 USER_DATAPUMP_JOBS\nORDER BY job_name;"
                    .into(),
                tr("显示当前用户的数据泵任务。断开连接不会停止服务器上的任务。"),
            )),
            Action::Full
            | Action::Differential
            | Action::Log
            | Action::Verify
            | Action::Restore => bail!(unsupported(options.action)),
        }
    }
}

fn existing(choice: Existing) -> &'static str {
    match choice {
        Existing::Skip => "SKIP",
        Existing::Append => "APPEND",
        Existing::Truncate => "TRUNCATE",
        Existing::Replace => "REPLACE",
    }
}

fn pump(options: &Options, db: &Source) -> Result<(String, &'static str)> {
    let export = options.action == Action::Export;
    let text = |value: &str| RULES.string(value);
    let file = checked(tr("文件名"), &options.file, 128)?;
    ensure!(
        file.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'%')),
        tr("文件名只能包含字母、数字、-、_、. 和 %")
    );
    let stem = file
        .rsplit_once('.')
        .map_or(file, |(stem, _)| stem)
        .replace('%', "");
    let directory = text(checked(tr("目录对象"), &options.directory, 128)?);
    let schema = if export {
        let known = [db.namespace.as_str(), options.places.schema.as_str()];
        let name = known.into_iter().find(|name| !name.is_empty());
        checked(tr("要导出的模式"), name.unwrap_or_default(), 128)?
    } else {
        checked(tr("来源模式"), &options.origin, 128)?
    };
    ensure!(
        options.tables.len() <= MAX_TABLES,
        tf!(
            "最多选择 {MAX_TABLES} 张表",
            "Select at most {MAX_TABLES} tables"
        )
    );
    // The filter values are SQL expressions inside a string, so names are escaped twice.
    let names = |names: &[&str]| {
        let list = names.iter().map(|name| text(name)).collect::<Vec<_>>();
        text(&format!("IN ({})", list.join(", ")))
    };
    let mut steps = vec![
        format!(
            "DBMS_DATAPUMP.ADD_FILE(job, {}, {directory}, NULL, \
             DBMS_DATAPUMP.KU$_FILE_TYPE_DUMP_FILE);",
            text(file)
        ),
        format!(
            "DBMS_DATAPUMP.ADD_FILE(job, {}, {directory}, NULL, \
             DBMS_DATAPUMP.KU$_FILE_TYPE_LOG_FILE);",
            text(&format!(
                "{stem}_{}.log",
                if export { "export" } else { "import" }
            ))
        ),
        format!(
            "DBMS_DATAPUMP.METADATA_FILTER(job, 'SCHEMA_EXPR', {});",
            names(&[schema])
        ),
    ];
    if !options.tables.is_empty() {
        let list = options
            .tables
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        steps.push(format!(
            "DBMS_DATAPUMP.METADATA_FILTER(job, 'NAME_EXPR', {}, 'TABLE');",
            names(&list)
        ));
        steps.push(
            "DBMS_DATAPUMP.METADATA_FILTER(job, 'INCLUDE_PATH_EXPR', 'IN (''TABLE'')');".into(),
        );
    }
    match options.content {
        Content::All => (),
        Content::Metadata => {
            steps.push("DBMS_DATAPUMP.DATA_FILTER(job, 'INCLUDE_ROWS', 0);".into());
        }
        Content::Data => {
            steps.push("DBMS_DATAPUMP.SET_PARAMETER(job, 'INCLUDE_METADATA', 0);".into());
        }
    }
    if export {
        if options.content != Content::Metadata {
            steps.push(SNAPSHOT.into());
        }
    } else {
        steps.push(format!(
            "DBMS_DATAPUMP.SET_PARAMETER(job, 'TABLE_EXISTS_ACTION', '{}');",
            existing(options.existing)
        ));
        if !options.target.trim().is_empty() && options.target.trim() != schema {
            steps.push(format!(
                "DBMS_DATAPUMP.METADATA_REMAP(job, 'REMAP_SCHEMA', {}, {});",
                text(schema),
                text(checked(tr("目标模式"), &options.target, 128)?)
            ));
        }
    }
    Ok((
        PUMP.replace("{operation}", if export { "'EXPORT'" } else { "'IMPORT'" })
            .replace("{steps}", &steps.join("\n  ")),
        if export {
            tr("文件写入服务器的目录对象，同名文件已存在时任务会失败。")
        } else {
            tr("从服务器目录读取文件并写入数据库。导入不在一个事务内，中断后已导入的对象会保留。")
        },
    ))
}

/// Exports all tables as of one moment. `FLASHBACK_TIME` is not used: Oracle maps a time to a
/// change number in steps of about three seconds, which leaves out rows committed just before.
/// Reading the exact number needs a privilege. Without it, every table is still complete.
const SNAPSHOT: &str = "BEGIN
    EXECUTE IMMEDIATE 'BEGIN :1 := SYS.DBMS_FLASHBACK.GET_SYSTEM_CHANGE_NUMBER; END;' USING OUT \
                        scn;
  EXCEPTION
    WHEN OTHERS THEN
      IF SQLCODE != -6550 THEN
        RAISE;
      END IF;
      DBMS_OUTPUT.PUT_LINE('No EXECUTE privilege on DBMS_FLASHBACK: each table is consistent, '
        || 'but tables may be exported as of different moments.');
  END;
  IF scn IS NOT NULL THEN
    DBMS_DATAPUMP.SET_PARAMETER(job, 'FLASHBACK_SCN', scn);
  END IF;";

/// Runs one Data Pump job and prints its log. A job that was set up but never started is removed.
const PUMP: &str = "DECLARE
  job NUMBER;
  scn NUMBER;
  state VARCHAR2(30) := 'UNDEFINED';
  status SYS.KU$_STATUS;
  lines SYS.KU$_LOGENTRY;
  started BOOLEAN := FALSE;
  item PLS_INTEGER;
  failure VARCHAR2(2000);
BEGIN
  DBMS_OUTPUT.ENABLE(NULL);
  job := DBMS_DATAPUMP.OPEN({operation}, 'SCHEMA');
  {steps}
  DBMS_DATAPUMP.START_JOB(job);
  started := TRUE;
  WHILE state NOT IN ('COMPLETED', 'STOPPED') LOOP
    DBMS_DATAPUMP.GET_STATUS(
      job,
      DBMS_DATAPUMP.KU$_STATUS_JOB_ERROR + DBMS_DATAPUMP.KU$_STATUS_JOB_STATUS
        + DBMS_DATAPUMP.KU$_STATUS_WIP,
      -1, state, status);
    lines := NULL;
    IF BITAND(status.mask, DBMS_DATAPUMP.KU$_STATUS_WIP) != 0 THEN
      lines := status.wip;
    ELSIF BITAND(status.mask, DBMS_DATAPUMP.KU$_STATUS_JOB_ERROR) != 0 THEN
      lines := status.error;
    END IF;
    IF lines IS NOT NULL THEN
      item := lines.FIRST;
      WHILE item IS NOT NULL LOOP
        DBMS_OUTPUT.PUT_LINE(lines(item).logtext);
        item := lines.NEXT(item);
      END LOOP;
    END IF;
  END LOOP;
  DBMS_DATAPUMP.DETACH(job);
  IF state != 'COMPLETED' THEN
    RAISE_APPLICATION_ERROR(-20001, 'Data Pump job ended in state ' || state);
  END IF;
EXCEPTION
  WHEN OTHERS THEN
    failure := SUBSTR(DBMS_UTILITY.FORMAT_ERROR_STACK, 1, 1900);
    IF job IS NOT NULL THEN
      BEGIN
        DBMS_DATAPUMP.GET_STATUS(job, DBMS_DATAPUMP.KU$_STATUS_JOB_ERROR, 0, state, status);
        IF status.error IS NOT NULL AND status.error.COUNT > 0 THEN
          failure := '';
          item := status.error.FIRST;
          WHILE item IS NOT NULL LOOP
            failure := SUBSTR(failure || status.error(item).logtext || CHR(10), 1, 1900);
            item := status.error.NEXT(item);
          END LOOP;
        END IF;
      EXCEPTION
        WHEN OTHERS THEN NULL;
      END;
    END IF;
    IF job IS NOT NULL AND NOT started THEN
      BEGIN
        DBMS_DATAPUMP.STOP_JOB(job, 1, 0);
      EXCEPTION
        WHEN OTHERS THEN NULL;
      END;
    END IF;
    RAISE_APPLICATION_ERROR(-20001, failure);
END;
/";
