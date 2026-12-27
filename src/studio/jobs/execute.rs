use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::*;
use crate::{
    db::{PageQueryRequest, QueryResultSet},
    engine::{DataModel, Transport},
    export,
    i18n::{tf, tr},
    import,
    local_file::publish,
    studio::{
        changes::{Destination, Plan},
        check_cancel, compare, model, mongo, monitor, redis, synthesis,
    },
};

enum Writer {
    Stream(Box<export::ExportStream>),
    Excel(Box<export::ExcelStream>),
}
impl Writer {
    fn new(format: Format, db: &Source, folder: &Path, name: &str) -> Result<Self> {
        let file = folder.join(format!("{name}.{}", format.extension()));
        Ok(match format {
            Format::Excel => Self::Excel(Box::new(export::ExcelStream::create(name, file)?)),
            Format::Stream(f) => Self::Stream(Box::new(export::ExportStream::create(
                f,
                db.kind.clone(),
                name,
                file,
            )?)),
        })
    }
    fn page(&mut self, page: &QueryResultSet, cancel: &CancellationToken) -> Result<()> {
        match self {
            Self::Stream(w) => w.write_page_cancellable(page, Some(cancel), None),
            Self::Excel(w) => w.write_page_cancellable(page, Some(cancel), None),
        }
    }
    fn finish(self) -> Result<PathBuf> {
        match self {
            Self::Stream(w) => w.finish(),
            Self::Excel(w) => w.finish(),
        }
    }
}

async fn stream_table(
    db: &Source,
    table: &str,
    format: Format,
    folder: &Path,
    cancel: &CancellationToken,
) -> Result<u64> {
    let schema = db.schema(table).await?;
    let mut writer = Writer::new(format, db, folder, "table")?;
    let order_by = export::table_export_order(&schema);
    let count = db.driver.count_rows(table, None).await?;
    let mut offset = 0u64;
    loop {
        check_cancel(cancel)?;
        let req = PageQueryRequest {
            table: table.into(),
            schema: (!db.namespace.is_empty()).then(|| db.namespace.clone()),
            offset,
            limit: 1000,
            where_clause: None,
            order_by: order_by.clone(),
        };
        let page = export::query_page_cancellable(db.driver.as_ref(), req, cancel).await?;
        let len = page.rows.len() as u64;
        writer.page(&page, cancel)?;
        offset += len;
        ensure!(offset <= count, tr("导出过程中行数变化，未生成文件"));
        if len < 1000 || offset == count {
            break;
        }
    }
    ensure!(
        offset == count && count == db.driver.count_rows(table, None).await?,
        tr("数据行数与导出前不一致，未生成文件")
    );
    check_cancel(cancel)?;
    writer.finish()?;
    Ok(count)
}

async fn backup(db: &Source, folder: &Path, cancel: &CancellationToken) -> Result<String> {
    match db.kind.info().model {
        DataModel::KeyValue => {
            let data = redis::archive::backup(db, "*", &folder.join("keys.tredis"), cancel).await?;
            Ok(tf!(
                "{} 个键 · 跳过 {}",
                "Keys: {} · {} skipped",
                data.keys,
                data.skipped
            ))
        }
        DataModel::Document => {
            let names = db.driver.list_tables(&db.namespace).await?;
            let info = mongo::archive::export(
                db,
                names,
                "",
                mongo::archive::Format::Archive,
                &folder.join("mongodb.zip"),
                cancel,
            )
            .await?;
            Ok(tf!(
                "{} 个集合 · {} 份文档 · {} 条提示",
                "Collections: {} · Documents: {} · Notices: {}",
                info.collections.len(),
                info.documents,
                info.notes.len()
            ))
        }
        _ if db.kind.info().transport == Transport::File => {
            db.driver
                .snapshot_sqlite(folder.join("database.sqlite"), cancel.clone())
                .await?;
            Ok(tr("SQLite 文件快照").into())
        }
        DataModel::Relational | DataModel::Analytical | DataModel::Bridge => {
            let (_, tables, rows) = export::dump_database_sql(
                db.driver.as_ref(),
                db.kind.clone(),
                &db.namespace,
                export::SqlDumpMode::StructureAndData,
                folder.join("database.sql"),
                cancel.clone(),
                Arc::default(),
            )
            .await?;
            Ok(tf!(
                "SQL 脚本 · {tables} 个对象 · {rows} 行",
                "SQL script · Objects: {tables} · Rows: {rows}"
            ))
        }
    }
}

async fn import_data(
    dest: Destination,
    table: &str,
    path: &Path,
    cancel: &CancellationToken,
) -> Result<String> {
    ensure!(path.is_file(), tr("导入文件不存在"));
    let file = path.to_owned();
    let (data, _) =
        tokio::task::spawn_blocking(move || import::load_file(&file, Default::default())).await??;
    let schema = dest.db.schema(table).await?;
    let mapping = import::default_mapping(&dest.db.kind, &data.columns, &schema);
    let columns = data
        .columns
        .iter()
        .zip(mapping)
        .map(|(header, target)| {
            target.with_context(|| {
                tf!(
                    "文件字段 {header} 无法映射到可写列，已停止导入",
                    "File column {header} cannot be mapped to a writable column, so the import \
                     stopped"
                )
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let unique = columns.iter().collect::<std::collections::BTreeSet<_>>();
    ensure!(unique.len() == columns.len(), tr("导入文件存在重名字段"));
    let mut plan = Plan::new(dest, schema, None);
    for row in &data.rows {
        check_cancel(cancel)?;
        plan.insert(&columns, row)?;
    }
    write(plan, cancel).await
}

async fn write(plan: Plan, cancel: &CancellationToken) -> Result<String> {
    check_cancel(cancel)?;
    if !plan.is_empty() {
        plan.apply().await?;
    }
    Ok(plan.summary())
}

fn destination(source: Source, binding: &Binding, provider: &dyn Connector) -> Result<Destination> {
    Ok(Destination {
        db: source,
        label: binding.label.clone(),
        read_only: provider.readonly(binding)?,
    })
}

pub(super) async fn run(
    step: &Step,
    provider: &dyn Connector,
    folder: &Path,
    cancel: &CancellationToken,
) -> Result<String> {
    check_cancel(cancel)?;
    let source = &step.source;
    let writer = step.action.target().unwrap_or(source);
    step.action.validate(&source.kind)?;
    ensure!(
        !step.action.writes() || !provider.readonly(writer)?,
        tr("目标连接只读")
    );
    let db = provider.open(source).await?;
    ensure!(db.kind == source.kind, tr("连接类型变化"));
    db.driver.ensure_can_reopen()?;
    check_cancel(cancel)?;
    match &step.action {
        Action::Backup => backup(&db, folder, cancel).await,
        Action::Export { table, format } => {
            let count = stream_table(&db, table, *format, folder, cancel).await?;
            Ok(tf!("{count} 行 · {}", "Rows: {count} · {}", format.label()))
        }
        Action::Query { sql, format } => {
            let data = tokio::select! {
                out=db.driver.execute_sql(sql)=>out?,
                _=cancel.cancelled()=>{let _=db.driver.cancel_running_query().await;bail!(tr("已停止查询"))}
            };
            let mut rows = 0usize;
            let mut files = 0;
            for (i, page) in data.iter().enumerate() {
                if page.columns.is_empty() {
                    continue;
                }
                let mut writer =
                    Writer::new(*format, &db, folder, &format!("result-{:02}", i + 1))?;
                writer.page(page, cancel)?;
                writer.finish()?;
                rows += page.rows.len();
                files += 1;
            }
            ensure!(files > 0, tr("查询没有可导出的结果集"));
            Ok(tf!(
                "{files} 份结果 · {rows} 行",
                "Results: {files} · Rows: {rows}"
            ))
        }
        Action::Dictionary => {
            let report = crate::studio::compare::live(&db, source.label.clone(), cancel).await?;
            ensure!(
                report.failures.is_empty(),
                tf!(
                    "{} 个对象未能读取，已停止导出",
                    "{} objects could not be read, so the export stopped",
                    report.failures.len()
                )
            );
            publish(
                folder.join("dictionary.json"),
                serde_json::to_vec_pretty(&report)?,
            )
            .await?;
            let template = crate::config::settings::load().dictionary_template;
            publish(folder.join("dictionary.html"), report.to_html(&template)).await?;
            Ok(report.stats())
        }
        Action::Metrics => {
            let report = monitor::read(&db, monitor::Topic::Summary).await?;
            publish(folder.join("metrics.csv"), report.csv()?).await?;
            Ok(tf!("{} 行", "Rows: {}", report.rows.len()))
        }
        Action::Model => {
            let doc = model::Document::reverse(&db, source.label.clone(), cancel).await?;
            let svg = doc.drawing().svg();
            publish(folder.join("model.svg"), svg).await?;
            publish(folder.join("model.json"), serde_json::to_vec_pretty(&doc)?).await?;
            Ok(doc.info())
        }
        Action::Dashboard => {
            let mut board = provider.board(source)?;
            board.validate()?;
            ensure!(!board.pages.is_empty(), tr("所选连接没有已保存的看板"));
            let mut objects = db.driver.list_tables(&db.namespace).await?;
            objects.extend(db.driver.list_views(&db.namespace).await?);
            let mut updated = 0;
            for i in 0..board.pages.len() {
                updated += board.refresh(i, &db, &objects, cancel).await?;
                publish(
                    folder.join(format!("page-{:02}.html", i + 1)),
                    board.pages[i].html(),
                )
                .await?;
            }
            Ok(tf!(
                "{} 页 · 刷新 {updated} 幅图表",
                "Pages: {} · Charts refreshed: {updated}",
                board.pages.len()
            ))
        }
        Action::Transfer { target, options } => {
            let target_db = if source.id == target.id {
                db.clone()
            } else {
                provider.open(target).await?
            };
            ensure!(target_db.kind == target.kind, tr("目标连接类型变化"));
            let plan = options
                .prepare(&db, destination(target_db, target, provider)?, cancel)
                .await?;
            ensure!(
                plan.warnings.is_empty(),
                tf!(
                    "传输存在需要确认的提示，请在多表传输中检查 · {}",
                    "The transfer has notices that need confirmation. Check them in multi-table \
                     transfer · {}",
                    plan.warnings.first().cloned().unwrap_or_default()
                )
            );
            check_cancel(cancel)?;
            if !plan.empty() {
                plan.apply().await?;
            }
            Ok(plan.summary())
        }
        Action::Generate {
            table,
            settings,
            count,
            seed,
        } => {
            let plan = synthesis::generate(
                destination(db, source, provider)?,
                table,
                settings.clone(),
                *count,
                *seed,
                cancel,
            )
            .await?;
            write(plan, cancel).await
        }
        Action::Mask {
            table,
            settings,
            copy,
        } => {
            let plan = synthesis::mask(
                destination(db, source, provider)?,
                table,
                settings.clone(),
                Some(copy.clone()),
                cancel,
            )
            .await?;
            write(plan, cancel).await
        }
        Action::Import { table, path } => {
            import_data(destination(db, source, provider)?, table, path, cancel).await
        }
        Action::MongoExport { collection, filter } => {
            let info = mongo::archive::export(
                &db,
                vec![collection.clone()],
                filter,
                mongo::archive::Format::Lines,
                &folder.join("documents.ndjson"),
                cancel,
            )
            .await?;
            Ok(tf!("{} 份文档", "Documents: {}", info.documents))
        }
        Action::MongoImport { collection, path } => {
            let file = path.clone();
            let stop = cancel.clone();
            let checked = tokio::task::spawn_blocking(move || {
                mongo::archive::Import::preview(&file, mongo_format(&file)?, &stop)
            })
            .await??;
            check_cancel(cancel)?;
            let report = checked
                .restore(&db, collection, false, false, provider.readonly(source)?)
                .await?;
            Ok(tf!("{} 份文档", "Documents: {}", report.documents))
        }
        Action::Script { sql } => {
            let sets = command(&db, sql, cancel).await?;
            Ok(tf!("已执行 · {} 份结果", "Done · Results: {}", sets.len()))
        }
        Action::SqlFile { path, destructive } => {
            ensure!(path.is_file(), tr("SQL 文件不存在"));
            let (progress, _) = tokio::sync::watch::channel(0);
            let count = crate::restore::restore_sql_file(
                path.clone(),
                db.driver.clone(),
                db.kind.clone(),
                progress,
                cancel.clone(),
                *destructive,
            )
            .await;
            settle(&db).await?;
            Ok(tf!("{} 条语句", "Statements: {}", count?))
        }
        Action::Structure { target, alter } => {
            let target_db = if source.id == target.id {
                db.clone()
            } else {
                provider.open(target).await?
            };
            ensure!(target_db.kind == target.kind, tr("目标连接类型变化"));
            structure(
                &db,
                source.label.clone(),
                destination(target_db, target, provider)?,
                *alter,
                cancel,
            )
            .await
        }
        Action::Maintain { task, table } => {
            let (sql, _) = task.sql(&db, table)?;
            let sets = command(&db, &sql, cancel).await?;
            let mut rows = 0;
            for (index, page) in sets.iter().enumerate() {
                if page.columns.is_empty() {
                    continue;
                }
                let name = format!("maintenance-{:02}", index + 1);
                let format = Format::Stream(export::StreamFormat::Csv);
                let mut writer = Writer::new(format, &db, folder, &name)?;
                writer.page(page, cancel)?;
                writer.finish()?;
                rows += page.rows.len();
            }
            Ok(tf!(
                "{} · {rows} 行结果",
                "{} · Result rows: {rows}",
                task.title()
            ))
        }
    }
}

/// Runs statements and stops them on the server when the job is cancelled.
async fn command(
    db: &Source,
    sql: &str,
    cancel: &CancellationToken,
) -> Result<Vec<QueryResultSet>> {
    let result = tokio::select! {
        result = db.driver.execute_sql(sql) => result,
        () = cancel.cancelled() => {
            db.driver.cancel_running_query().await.context(tr("无法停止正在执行的语句"))?;
            bail!(tr("已停止执行"))
        }
    };
    settle(db).await?;
    result
}

/// A script must not leave its transaction to the next step.
async fn settle(db: &Source) -> Result<()> {
    if db.driver.editor_transaction().is_open() {
        db.driver.execute_sql("ROLLBACK").await?;
        bail!(tr("脚本没有结束自己的事务，已回滚"));
    }
    Ok(())
}

async fn structure(
    source: &Source,
    label: String,
    target: Destination,
    alter: bool,
    cancel: &CancellationToken,
) -> Result<String> {
    let left = compare::live(source, label, cancel).await?;
    let right = compare::live(&target.db, target.label.clone(), cancel).await?;
    for report in [&left, &right] {
        ensure!(
            report.failures.is_empty(),
            tf!(
                "{} 个对象未能读取，已停止同步",
                "{} objects could not be read, so the sync stopped",
                report.failures.len()
            )
        );
    }
    let plan =
        compare::sync::Plan::build_with_options(target, &left, &right, None, alter, false, cancel)?;
    check_cancel(cancel)?;
    if plan.steps.is_empty() {
        return Ok(tr("结构一致").into());
    }
    let picked = (0..plan.steps.len()).collect();
    let tables = plan.apply(&picked).await?;
    Ok(tf!(
        "{} 项变更 · {} 张表",
        "Changes: {} · Tables: {}",
        plan.steps.len(),
        tables.len()
    ))
}
