//! Single-line SQL console meta commands. The MongoDB parser handles
//! both abbreviated shell expressions and Extended JSON, including batches.

use anyhow::{Context, Result, bail, ensure};

use crate::{
    config::connection::DatabaseKind,
    engine::MetaCommand,
    i18n::{tf, tr},
};

fn validate_ident(name: &str) -> Result<&str> {
    let trimmed = name.trim();
    ensure!(
        !trimmed.is_empty() && trimmed.len() <= 128,
        tr("对象名称长度无效（1..=128 字节）")
    );
    ensure!(
        trimmed
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-' | '$')),
        tr("对象名称包含非法字符")
    );
    Ok(trimmed)
}

/// Translate a console meta-command to SQL, leaving regular input untouched.
pub fn translate_console_command(
    input: &str,
    kind: &DatabaseKind,
    namespace: &str,
) -> Option<Result<String>> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.contains('\n') {
        return None;
    }
    if trimmed.starts_with('\\') {
        return Some(translate_meta(trimmed, kind, namespace));
    }
    None
}

fn translate_meta(cmd: &str, kind: &DatabaseKind, namespace: &str) -> Result<String> {
    let mut parts = cmd.split_whitespace();
    let op = parts.next().unwrap_or_default();
    let arg = parts.next();
    if parts.next().is_some() {
        bail!(tr("控制台命令参数过多"));
    }
    let command = match op {
        "\\dt" => MetaCommand::Tables { namespace },
        "\\dv" => MetaCommand::Views { namespace },
        "\\dn" => MetaCommand::Schemas,
        "\\l" => MetaCommand::Databases,
        "\\d" => MetaCommand::Describe {
            namespace,
            table: validate_ident(arg.unwrap_or_default())?,
        },
        _ => bail!(tf!(
            "未知控制台命令 {op}（支持 \\dt、\\dv、\\dn、\\l、\\d <table>）",
            "Unknown console command {op} (supports \\dt, \\dv, \\dn, \\l, \\d <table>)"
        )),
    };
    kind.engine().console(command).with_context(|| {
        tf!(
            "当前数据库不支持 {op}",
            "This database does not support {op}"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::translate_console_command;
    use crate::config::connection::DatabaseKind;

    #[test]
    fn test_should_translate_meta_commands() -> anyhow::Result<()> {
        assert!(translate_console_command("SELECT 1", &DatabaseKind::Postgres, "public").is_none());
        let dt_pg = translate_console_command("\\dt", &DatabaseKind::Postgres, "public")
            .transpose()?
            .unwrap_or_default();
        assert!(dt_pg.contains("pg_catalog.pg_tables"));
        let d_sqlite = translate_console_command("\\d orders", &DatabaseKind::Sqlite, "main")
            .transpose()?
            .unwrap_or_default();
        assert_eq!(d_sqlite, "PRAGMA table_info(\"orders\");");
        assert!(
            translate_console_command("\\d bad;name", &DatabaseKind::Sqlite, "main")
                .transpose()
                .is_err()
        );
        Ok(())
    }
}
