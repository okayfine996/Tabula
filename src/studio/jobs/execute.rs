use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::*;
use crate::{
    db::{PageQueryRequest, QueryResultSet},
    export, import,
    local_file::publish,
    studio::{
        changes::{Destination, Plan},
        check_cancel, model, mongo, monitor, redis, synthesis,
    },
};

enum Writer {
    Stream(export::ExportStream),
    Excel(Box<export::ExcelStream>),
}
impl Writer {
    fn new(format: Format, db: &Source, folder: &Path, name: &str) -> Result<Self> {
        let file = folder.join(format!("{name}.{}", format.extension()));
        Ok(match format {
            Format::Excel => Self::Excel(Box::new(export::ExcelStream::create(name, file)?)),
            Format::Stream(f) => Self::Stream(export::ExportStream::create(
                f,
                db.kind.clone(),
                name,
                file,
            )?),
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
        ensure!(offset <= count, "导出过程中行数变化，未生成文件");
        if len < 1000 || offset == count {
            break;
        }
    }
    ensure!(
        offset == count && count == db.driver.count_rows(table, None).await?,
        "数据行数与导出前不一致，未生成文件"
    );
    check_cancel(cancel)?;
    writer.finish()?;
    Ok(count)
}

async fn backup(db: &Source, folder: &Path, cancel: &CancellationToken) -> Result<String> {
    match db.kind {
        Db::Redis => {
            let data = redis::archive::backup(db, "*", &folder.join("keys.tredis"), cancel).await?;
            Ok(format!("{} 个键 · 跳过 {}", data.keys, data.skipped))
        }
        Db::MongoDb => {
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
            Ok(format!(
                "{} 个集合 · {} 份文档 · {} 条提示",
                info.collections.len(),
                info.documents,
                info.notes.len()
            ))
        }
        Db::Sqlite => {
            db.driver
                .snapshot_sqlite(folder.join("database.sqlite"), cancel.clone())
                .await?;
            Ok("SQLite 文件快照".into())
        }
        _ => {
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
            Ok(format!("SQL 脚本 · {tables} 个对象 · {rows} 行"))
        }
    }
}

async fn import_data(
    dest: Destination,
    table: &str,
    path: &Path,
    cancel: &CancellationToken,
) -> Result<String> {
    ensure!(path.is_file(), "导入文件不存在");
    let file = path.to_owned();
    let (data, _) =
        tokio::task::spawn_blocking(move || import::load_file(&file, Default::default())).await??;
    let schema = dest.db.schema(table).await?;
    let mut used = std::collections::BTreeSet::new();
    for header in &data.columns {
        ensure!(used.insert(header), "导入文件存在重名字段");
        ensure!(
            schema
                .columns
                .iter()
                .any(|f| f.name == *header && !import::is_non_importable_column(&dest.db.kind, f)),
            "文件字段 {header} 无法映射到可写列，已停止导入"
        );
    }
    let mut plan = Plan::new(dest, schema, None);
    for row in &data.rows {
        check_cancel(cancel)?;
        plan.insert(&data.columns, row)?;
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
    let writer = match &step.action {
        Action::Transfer { target, .. } => target,
        _ => source,
    };
    step.action.validate(&source.kind)?;
    ensure!(
        !step.action.writes() || !provider.readonly(writer)?,
        "目标连接只读"
    );
    let db = provider.open(source).await?;
    ensure!(db.kind == source.kind, "连接类型变化");
    db.driver.ensure_can_reopen()?;
    check_cancel(cancel)?;
    match &step.action {
        Action::Backup => backup(&db, folder, cancel).await,
        Action::Export { table, format } => {
            let count = stream_table(&db, table, *format, folder, cancel).await?;
            Ok(format!("{count} 行 · {}", format.label()))
        }
        Action::Query { sql, format } => {
            let data = tokio::select! {
                out=db.driver.execute_sql(sql)=>out?,
                _=cancel.cancelled()=>{let _=db.driver.cancel_running_query().await;bail!("已停止查询")}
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
            ensure!(files > 0, "查询没有可导出的结果集");
            Ok(format!("{files} 份结果 · {rows} 行"))
        }
        Action::Dictionary => {
            let report = crate::studio::compare::live(&db, source.label.clone(), cancel).await?;
            ensure!(
                report.failures.is_empty(),
                "{} 个对象未能读取，已停止导出",
                report.failures.len()
            );
            publish(
                folder.join("dictionary.json"),
                serde_json::to_vec_pretty(&report)?,
            )
            .await?;
            publish(folder.join("dictionary.html"), report.to_html()).await?;
            Ok(report.stats())
        }
        Action::Metrics => {
            let report = monitor::read(&db, monitor::Topic::Summary).await?;
            publish(folder.join("metrics.csv"), report.csv()?).await?;
            Ok(format!("{} 行", report.rows.len()))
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
            ensure!(!board.pages.is_empty(), "所选连接没有已保存的看板");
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
            Ok(format!("{} 页 · 刷新 {updated} 幅图表", board.pages.len()))
        }
        Action::Transfer { target, options } => {
            let target_db = if source.id == target.id {
                db.clone()
            } else {
                provider.open(target).await?
            };
            ensure!(target_db.kind == target.kind, "目标连接类型变化");
            let plan = options
                .prepare(&db, destination(target_db, target, provider)?, cancel)
                .await?;
            ensure!(
                plan.warnings.is_empty(),
                "传输存在需要确认的提示，请在多表传输中检查 · {}",
                plan.warnings.first().cloned().unwrap_or_default()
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
            Ok(format!("{} 份文档", info.documents))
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
            Ok(format!("{} 份文档", report.documents))
        }
    }
}
