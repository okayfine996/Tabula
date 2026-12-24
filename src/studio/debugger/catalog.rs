use sqlx::AssertSqlSafe;

use super::*;
use crate::i18n::{tf, tr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    PlPgSql,
    PlSql,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Routine {
    pub id: i64,
    /// The package that contains the routine.
    pub package: Option<String>,
    pub signature: String,
    pub name: String,
    pub schema: String,
    pub procedure: bool,
}

pub struct Catalog {
    pub routines: Vec<Routine>,
    pub status: String,
    pub available: bool,
}

pub(super) fn pool(db: &Source) -> Result<&sqlx::PgPool> {
    db.driver
        .postgres_pool()
        .context(tr("PL/pgSQL 调试需要 PostgreSQL 原生连接"))
}

const ROUTINES: &str = r#"
    SELECT p.oid::bigint, p.proname, n.nspname, p.prokind = 'p',
           pg_catalog.pg_get_function_identity_arguments(p.oid)
      FROM pg_catalog.pg_proc p
      JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
      JOIN pg_catalog.pg_language l ON l.oid = p.prolang
     WHERE n.nspname = COALESCE(NULLIF($1, ''), current_schema())
       AND p.prokind IN ('f', 'p') AND l.lanname = 'plpgsql'
       AND pg_catalog.has_function_privilege(p.oid, 'EXECUTE')
"#;

fn routine(r: &sqlx::postgres::PgRow) -> Result<Routine> {
    let name: String = r.try_get(1)?;
    let args: String = r.try_get(4)?;
    Ok(Routine {
        id: r.try_get(0)?,
        package: None,
        signature: format!("{name}({args})"),
        name,
        schema: r.try_get(2)?,
        procedure: r.try_get(3)?,
    })
}

fn patched(version: &str) -> bool {
    let mut pieces = version.split('.');
    matches!(
        (
            pieces.next().and_then(|v| v.parse::<u32>().ok()),
            pieces.next().and_then(|v| v.parse::<u32>().ok())
        ),
        (Some(1), Some(2..)) | (Some(2..), Some(_))
    )
}

/// Resolve the extension's actual namespace. Do not run CREATE EXTENSION,
/// alter server settings or look up arbitrary functions on the search path.
pub(super) async fn extension(conn: &mut PgConnection) -> Result<(String, String)> {
    let row = sqlx::query(r#"
       SELECT n.nspname, x.extversion,
              pg_catalog.has_schema_privilege(n.oid,'USAGE'),
              (SELECT setting FROM pg_catalog.pg_settings WHERE name='shared_preload_libraries'),
              (SELECT count(DISTINCT p.proname)
               FROM pg_catalog.pg_proc p
               JOIN pg_catalog.pg_depend d ON d.objid=p.oid AND d.classid='pg_catalog.pg_proc'::regclass
                AND d.refclassid='pg_catalog.pg_extension'::regclass AND d.refobjid=x.oid AND d.deptype='e'
               WHERE p.pronamespace=x.extnamespace
                 AND p.proname IN ('pldbg_oid_debug','pldbg_attach_to_port','pldbg_wait_for_breakpoint',
                   'pldbg_abort_target','pldbg_step_over','pldbg_step_into','pldbg_continue','pldbg_select_frame',
                   'pldbg_get_source','pldbg_get_stack','pldbg_get_variables','pldbg_get_breakpoints',
                   'pldbg_set_breakpoint','pldbg_drop_breakpoint')
                 AND pg_catalog.has_function_privilege(p.oid,'EXECUTE'))
         FROM pg_catalog.pg_extension x
         JOIN pg_catalog.pg_namespace n ON n.oid=x.extnamespace
        WHERE x.extname='pldbgapi'
    "#).fetch_optional(conn).await?
        .context(tr("当前库没有 pldbgapi。请让管理员在开发库预加载 plugin_debugger 并启用扩展。"))?;
    let version: String = row.try_get(1)?;
    ensure!(
        patched(&version),
        tf!(
            "pldbgapi {version} 过旧，请先升级 pldebugger 至 1.11 或以上并将扩展更新至 1.2 或以上",
            "pldbgapi {version} is too old. Upgrade pldebugger to 1.11 or later and update the \
             extension to 1.2 or later"
        )
    );
    if let Some(setting) = row.try_get::<Option<String>, _>(3)? {
        ensure!(
            setting.split(',').any(
                |s| s
                    .trim()
                    .trim_matches('"')
                    .rsplit('/')
                    .next()
                    .is_some_and(|v| matches!(
                        v,
                        "plugin_debugger" | "plugin_debugger.so" | "plugin_debugger.dll"
                    ))
            ),
            tr("服务器没有预加载 plugin_debugger，请联系数据库管理员")
        );
    }
    ensure!(
        row.try_get::<bool, _>(2)? && row.try_get::<i64, _>(4)? == 14,
        tr("当前角色缺少 pldbgapi 的调试权限，请联系管理员")
    );
    Ok((quote(row.try_get(0)?), version))
}

pub(super) async fn catalog(db: &Source) -> Result<Catalog> {
    let mut conn = pool(db)?.acquire().await?;
    let (status, available) = match extension(&mut conn).await {
        Ok((_, version)) => (format!("pldbgapi {version}"), true),
        Err(err) => (err.to_string(), false),
    };
    let routines = sqlx::query(AssertSqlSafe(format!("{ROUTINES} ORDER BY 2,5")))
        .bind(&db.namespace)
        .fetch_all(&mut *conn)
        .await?
        .iter()
        .map(routine)
        .collect::<Result<_>>()?;
    Ok(Catalog {
        routines,
        status,
        available,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Argument {
    pub name: String,
    pub data_type: String,
    pub(super) cast: String,
    pub(super) output_only: bool,
    /// Whether the call returns a value through this argument.
    pub(super) output: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub language: Language,
    pub routine: Routine,
    pub source: String,
    pub returns: String,
    pub issue: Option<String>,
    /// The statement that resolves `issue` by adding debug information to the object.
    pub compile: Option<String>,
    /// The local type that receives a PL/SQL function's result.
    pub(super) result: Option<String>,
    pub(super) args: Vec<Argument>,
    pub(super) strict: bool,
    pub(super) revision: String,
}

pub(super) async fn plan(db: &Source, id: i64) -> Result<Plan> {
    let mut conn = pool(db)?.acquire().await?;
    load(&mut conn, &db.namespace, id).await
}

pub(super) async fn load(conn: &mut PgConnection, schema: &str, id: i64) -> Result<Plan> {
    let row = sqlx::query(AssertSqlSafe(format!(
        "{ROUTINES} AND p.oid=$2::bigint::oid"
    )))
    .bind(schema)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?
    .context(tr("对象已更改或无执行权限，请刷新列表"))?;
    let routine = routine(&row)?;
    let row = sqlx::query(r#"
        SELECT p.prosrc, COALESCE(pg_catalog.pg_get_function_result(p.oid),'过程'),
               p.proisstrict, p.xmin::text, p.prorettype IN ('trigger'::regtype,'event_trigger'::regtype),
               p.proowner=current_user::regrole OR current_setting('is_superuser')='on'
        FROM pg_catalog.pg_proc p
        WHERE p.oid=$1::bigint::oid AND pg_catalog.octet_length(p.prosrc) <= 524288
    "#).bind(id).fetch_optional(&mut *conn).await?.context(tr("函数已删除或源码超过 512 KiB"))?;
    let source: String = row.try_get(0)?;
    ensure!(source.lines().count() <= 20000, tr("函数源码超过两万行"));
    let mut issue = if row.try_get::<bool, _>(4)? {
        Some(tr("触发器函数需要真实触发上下文，无法直接调用").into())
    } else if !row.try_get::<bool, _>(5)? {
        Some(tr("当前角色不是此对象的所有者，无法设置调试断点").into())
    } else {
        None
    };
    let fields = sqlx::query(r#"
        SELECT p.proargnames[a.i], COALESCE(p.proargmodes[a.i]::text,'i'),
               pg_catalog.format_type(t.oid,NULL), n.nspname, t.typname, t.typtype='p'
        FROM pg_catalog.pg_proc p
        JOIN LATERAL unnest(COALESCE(p.proallargtypes,p.proargtypes::oid[])) WITH ORDINALITY a(typ,i) ON true
        JOIN pg_catalog.pg_type t ON t.oid=a.typ
        JOIN pg_catalog.pg_namespace n ON n.oid=t.typnamespace
        WHERE p.oid=$1::bigint::oid ORDER BY a.i
    "#).bind(id).fetch_all(conn).await?;
    let mut args = vec![];
    for r in fields {
        let mode: &str = r.try_get(1)?;
        let output_only = matches!(mode, "o" | "t");
        if output_only && !routine.procedure {
            continue;
        }
        if mode == "v" || r.try_get::<bool, _>(5)? {
            issue = Some(tr("暂不支持可变参数或多态参数，仍可查看源码").into());
        }
        args.push(Argument {
            name: r
                .try_get::<Option<String>, _>(0)?
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("${}", args.len() + 1)),
            data_type: r.try_get(2)?,
            cast: format!("{}.{}", quote(r.try_get(3)?), quote(r.try_get(4)?)),
            output_only,
            output: mode != "i",
        });
    }
    Ok(Plan {
        language: Language::PlPgSql,
        compile: None,
        result: None,
        routine,
        source,
        returns: tr(row.try_get(1)?).to_owned(),
        strict: row.try_get(2)?,
        revision: row.try_get(3)?,
        args,
        issue,
    })
}

impl Plan {
    pub fn inputs(&self) -> impl Iterator<Item = &Argument> {
        self.args.iter().filter(|a| !a.output_only)
    }

    pub fn check(&self, values: &[Option<String>]) -> Result<()> {
        if let Some(issue) = &self.issue {
            anyhow::bail!("{issue}")
        }
        ensure!(
            self.inputs().count() == values.len(),
            tr("参数个数与签名不符")
        );
        ensure!(
            !self.strict || values.iter().all(Option::is_some),
            tr("严格模式函数遇到 NULL 不会执行，请填写所有参数")
        );
        ensure!(
            values
                .iter()
                .flatten()
                .all(|v| v.len() <= 65536 && !v.contains('\0')),
            tr("参数不能含零字节或超过 64 KiB")
        );
        if self.language == Language::PlSql {
            for (argument, value) in self.inputs().zip(values) {
                let Some(value) = value else { continue };
                ensure!(
                    argument.cast != "BOOLEAN"
                        || ["true", "false"]
                            .iter()
                            .any(|v| value.eq_ignore_ascii_case(v)),
                    tf!(
                        "参数 {} 只能填写 TRUE 或 FALSE",
                        "Argument {} must be TRUE or FALSE",
                        argument.name
                    )
                );
                ensure!(
                    value.len() <= 32767,
                    tf!(
                        "参数 {} 超过 32767 字节",
                        "Argument {} exceeds 32767 bytes",
                        argument.name
                    )
                );
            }
        }
        Ok(())
    }

    pub fn statement(&self) -> String {
        if self.language == Language::PlSql {
            return plsql::statement(self);
        }
        let mut n = 0;
        let args = self
            .args
            .iter()
            .map(|arg| {
                if arg.output_only {
                    return format!("NULL::{}", arg.cast);
                }
                n += 1;
                format!("(${n}::pg_catalog.text)::{}", arg.cast)
            })
            .collect::<Vec<_>>()
            .join(", ");
        let call = format!(
            "{}.{}({args})",
            quote(&self.routine.schema),
            quote(&self.routine.name)
        );
        if self.routine.procedure {
            format!("CALL {call}")
        } else {
            format!("SELECT pg_catalog.left(t::pg_catalog.text, 8193) FROM {call} AS t LIMIT 101")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_accepts_patched_language_debug_api() {
        for (v, ok) in [
            ("1.1", false),
            ("1.2", true),
            ("1.11", true),
            ("2.0", true),
            ("unverified", false),
            ("1.0.17", false),
        ] {
            assert_eq!(patched(v), ok)
        }
    }
}
