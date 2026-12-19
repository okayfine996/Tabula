//! Export results and tables, back up a database and restore a SQL file.
use super::*;

impl Workspace {
    fn begin_export(&mut self) -> Option<tokio_util::sync::CancellationToken> {
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock() = "请等待当前操作完成".into();
            return None;
        }
        let token = tokio_util::sync::CancellationToken::new();
        self.export_progress = Arc::new(AtomicU64::new(0));
        self.export_cancel = Some(token.clone());
        Some(token)
    }

    fn watch_export_progress(&self, cx: &mut Context<Self>, label: String) {
        let progress = self.export_progress.clone();
        let notice = self.notice.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(200))
                    .await;
                let keep_watching = this
                    .update(cx, |state, cx| {
                        if !Arc::ptr_eq(&state.export_progress, &progress) {
                            return false;
                        }
                        let Some(cancel) = state.export_cancel.as_ref() else {
                            return false;
                        };
                        if cancel.is_cancelled() {
                            *notice.lock() = "正在取消导出…".to_string();
                        } else {
                            *notice.lock() = label.clone();
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_watching {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn write_current(
        &mut self,
        format: &'static str,
        destination: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        let results = self.results.lock();
        let Some(result) = results
            .get(self.selected_result.min(results.len().saturating_sub(1)))
            .cloned()
        else {
            *self.notice.lock() = "尚无可导出的结果".into();
            return;
        };
        drop(results);
        let notice = self.notice.clone();
        let kind = self
            .active
            .as_ref()
            .map(|active| active.config.kind.clone())
            .unwrap_or(DatabaseKind::Sqlite);
        let sql_table = if self.grid_query {
            self.selected_table.lock().clone()
        } else {
            None
        }
        .unwrap_or_else(|| "exported_data".into());
        if format == "sql" && matches!(kind, DatabaseKind::MongoDb | DatabaseKind::Redis) {
            *self.notice.lock() = "MongoDB 和 Redis 暂不支持导出为 SQL INSERT".into();
            cx.notify();
            return;
        }
        let Some(cancel) = self.begin_export() else {
            return;
        };
        let was_cancelled = cancel.clone();
        let progress = self.export_progress.clone();
        self.watch_export_progress(cx, format!("正在导出查询结果 · {format}"));
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let saved = runtime
                .run(async move {
                    let cancel_for_write = cancel.clone();
                    let progress_for_write = progress.clone();
                    tokio::task::spawn_blocking(move || {
                        if format == "xlsx" {
                            let mut workbook = export::ExcelStream::create("Results", destination)?;
                            workbook.write_page_cancellable(
                                &result,
                                Some(&cancel_for_write),
                                Some(&progress_for_write),
                            )?;
                            if cancel_for_write.is_cancelled() {
                                anyhow::bail!("Export cancelled");
                            }
                            return workbook.finish();
                        }
                        let stream_format = export::StreamFormat::parse(format)?;
                        let mut stream = export::ExportStream::create(
                            stream_format,
                            kind,
                            &sql_table,
                            destination,
                        )?;
                        stream.write_page_cancellable(
                            &result,
                            Some(&cancel_for_write),
                            Some(&progress_for_write),
                        )?;
                        if cancel_for_write.is_cancelled() {
                            anyhow::bail!("Export cancelled");
                        }
                        stream.finish()
                    })
                    .await?
                })
                .await;
            let completed = saved.as_ref().ok().and_then(|r| r.as_ref().ok()).cloned();
            match saved {
                Ok(Ok(path)) => {
                    *notice.lock() = format!(
                        "已导出 · {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    )
                }
                Ok(Err(_)) | Err(_) if was_cancelled.is_cancelled() => {
                    *notice.lock() = "已取消导出查询结果".into()
                }
                Ok(Err(error)) => *notice.lock() = format!("导出失败 · {error}"),
                Err(error) => *notice.lock() = format!("导出失败 · {error}"),
            };
            let _ = this.update(cx, |state, cx| {
                if completed.is_some() {
                    state.last_export = completed;
                }
                state.export_cancel = None;
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn write_named_table(
        &mut self,
        table: String,
        format: export::StreamFormat,
        destination: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.active.clone() else {
            return;
        };
        if matches!(format, export::StreamFormat::Sql)
            && matches!(
                active.config.kind.clone(),
                DatabaseKind::MongoDb | DatabaseKind::Redis
            )
        {
            *self.notice.lock() = "MongoDB 和 Redis 暂不支持导出为 SQL INSERT".into();
            return;
        }
        let Some(cancel) = self.begin_export() else {
            return;
        };
        let was_cancelled = cancel.clone();
        *self.notice.lock() = format!("正在导出 {table}…");
        self.watch_export_progress(cx, format!("正在导出 {table}"));
        let notice = self.notice.clone();
        let runtime = self.runtime.clone();
        let progress = self.export_progress.clone();
        let database = active.config.catalog_namespace().to_owned();
        let kind = active.config.kind.clone();
        let query_schema =
            (kind == DatabaseKind::Postgres && !database.is_empty()).then(|| database.clone());
        let driver = active.driver.clone();
        let dump_mode = export::SqlDumpMode::DataOnly;
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    let schema = driver.describe_table(&database, &table).await?;
                    if matches!(format, export::StreamFormat::Sql) {
                        let progress = progress.clone();
                        let mut stream = export::SqlDumpStream::create(
                            kind.clone(),
                            &table,
                            dump_mode,
                            query_schema.as_deref(),
                            matches!(
                                dump_mode,
                                export::SqlDumpMode::StructureOnly
                                    | export::SqlDumpMode::StructureAndData
                            )
                            .then_some(&schema),
                            destination,
                        )?;
                        let identity_insert = kind == DatabaseKind::SqlServer
                            && !matches!(dump_mode, export::SqlDumpMode::StructureOnly)
                            && schema
                                .columns
                                .iter()
                                .any(|column| column.extra.starts_with("IDENTITY("));
                        if identity_insert {
                            stream.set_identity_insert(&table, true)?;
                        }
                        if !matches!(dump_mode, export::SqlDumpMode::StructureOnly) {
                            let page_size = 1000_u32;
                            let mut offset = 0_u64;
                            loop {
                                if cancel.is_cancelled() {
                                    anyhow::bail!("Export cancelled");
                                }
                                let page = export::query_page_cancellable(
                                    driver.as_ref(),
                                    crate::db::PageQueryRequest {
                                        table: table.clone(),
                                        schema: query_schema.clone(),
                                        limit: page_size,
                                        offset,
                                        order_by: export::table_export_order(&schema),
                                        where_clause: None,
                                    },
                                    &cancel,
                                )
                                .await?;
                                let rows = page.rows.len();
                                stream.write_page_with_schema_cancellable(
                                    &page,
                                    &schema,
                                    Some(&cancel),
                                )?;
                                progress
                                    .store(offset.saturating_add(rows as u64), Ordering::Relaxed);
                                if rows < page_size as usize {
                                    break;
                                }
                                offset = offset.saturating_add(rows as u64);
                            }
                        }
                        if identity_insert {
                            stream.set_identity_insert(&table, false)?;
                        }
                        if cancel.is_cancelled() {
                            anyhow::bail!("Export cancelled");
                        }
                        return stream.finish();
                    }
                    let mut stream =
                        export::ExportStream::create(format, kind.clone(), &table, destination)?;
                    let progress = progress.clone();
                    let page_size = 1000_u32;
                    let mut offset = 0_u64;
                    loop {
                        if cancel.is_cancelled() {
                            anyhow::bail!("Export cancelled");
                        }
                        let page = export::query_page_cancellable(
                            driver.as_ref(),
                            crate::db::PageQueryRequest {
                                table: table.clone(),
                                schema: query_schema.clone(),
                                limit: page_size,
                                offset,
                                order_by: export::table_export_order(&schema),
                                where_clause: None,
                            },
                            &cancel,
                        )
                        .await?;
                        let rows = page.rows.len();
                        stream.write_page_cancellable(&page, Some(&cancel), None)?;
                        progress.store(offset.saturating_add(rows as u64), Ordering::Relaxed);
                        if rows < page_size as usize {
                            break;
                        }
                        offset = offset.saturating_add(rows as u64);
                    }
                    if cancel.is_cancelled() {
                        anyhow::bail!("Export cancelled");
                    }
                    stream.finish()
                })
                .await;
            let completed = result.as_ref().ok().and_then(|r| r.as_ref().ok()).cloned();
            match result {
                Ok(Ok(path)) => {
                    *notice.lock() = format!(
                        "已导出 · {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    )
                }
                Ok(Err(error)) | Err(error) => {
                    *notice.lock() = if was_cancelled.is_cancelled() {
                        export_cancelled_notice("导出表", &error)
                    } else {
                        format!("导出表失败 · {error}")
                    }
                }
            }
            let _ = this.update(cx, |state, cx| {
                if completed.is_some() {
                    state.last_export = completed;
                }
                state.export_cancel = None;
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn write_table_xlsx(
        &mut self,
        table: String,
        destination: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.active.clone() else {
            return;
        };
        let Some(cancel) = self.begin_export() else {
            return;
        };
        let was_cancelled = cancel.clone();
        let driver = active.driver.clone();
        let database = active.config.catalog_namespace().to_owned();
        let query_schema = (active.config.kind == DatabaseKind::Postgres && !database.is_empty())
            .then(|| database.clone());
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        *notice.lock() = format!("正在导出 {table} 到 Excel…");
        self.watch_export_progress(cx, format!("正在导出 {table} 到 Excel"));
        let progress = self.export_progress.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    let schema = driver.describe_table(&database, &table).await?;
                    let mut workbook = export::ExcelStream::create(&table, destination)?;
                    let progress = progress.clone();
                    let mut offset = 0_u64;
                    let page_size = 1000_u32;
                    loop {
                        if cancel.is_cancelled() {
                            anyhow::bail!("Export cancelled");
                        }
                        let page = export::query_page_cancellable(
                            driver.as_ref(),
                            crate::db::PageQueryRequest {
                                table: table.clone(),
                                schema: query_schema.clone(),
                                limit: page_size,
                                offset,
                                order_by: export::table_export_order(&schema),
                                where_clause: None,
                            },
                            &cancel,
                        )
                        .await?;
                        let rows = page.rows.len();
                        workbook.write_page_cancellable(&page, Some(&cancel), None)?;
                        progress.store(offset.saturating_add(rows as u64), Ordering::Relaxed);
                        if rows < page_size as usize {
                            break;
                        }
                        offset = offset.saturating_add(rows as u64);
                    }
                    if cancel.is_cancelled() {
                        anyhow::bail!("Export cancelled");
                    }
                    workbook.finish()
                })
                .await;
            let completed = result.as_ref().ok().and_then(|r| r.as_ref().ok()).cloned();
            match result {
                Ok(Ok(path)) => {
                    *notice.lock() = format!(
                        "已导出 · {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    )
                }
                Ok(Err(error)) | Err(error) => {
                    *notice.lock() = if was_cancelled.is_cancelled() {
                        export_cancelled_notice("导出 Excel", &error)
                    } else {
                        format!("导出 Excel 失败 · {error:#}")
                    }
                }
            }
            let _ = this.update(cx, |state, cx| {
                if completed.is_some() {
                    state.last_export = completed;
                }
                state.export_cancel = None;
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn restore_sql_file(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        if self.editor_transaction().is_open() {
            self.warn_about_transaction(cx);
            return;
        }
        let Some(active) = self.active.clone() else {
            *self.notice.lock() = "执行脚本前请先连接数据库".into();
            return;
        };
        if active.config.read_only {
            *self.notice.lock() = "只读连接无法恢复 SQL 文件".into();
            return;
        }
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock() = "请等待当前操作完成".into();
            return;
        }
        if active.config.safe_mode {
            let runtime = self.runtime.clone();
            let kind = active.config.kind.clone();
            let path_to_scan = path.clone();
            let notice = self.notice.clone();
            self.is_importing = true;
            *notice.lock() = format!("正在检查高风险语句 · {}", path.display());
            cx.spawn(async move |this, cx| {
                let result = runtime
                    .run_blocking(move || {
                        crate::restore::file_contains_unsafe_statement(&path_to_scan, &kind)
                    })
                    .await;
                let _ = this.update(cx, |state, cx| {
                    state.is_importing = false;
                    match result {
                        Ok(true) => {
                            state.danger_pending = true;
                            state.pending_restore_path = Some(path.clone());
                            state.pending_sql = None;
                            *notice.lock() =
                                format!("文件包含高风险语句，请核对后再恢复 · {}", path.display());
                        }
                        Ok(false) => state.start_restore_sql_file(path, false, cx),
                        Err(error) => {
                            *notice.lock() = format!("检查 SQL 文件失败 · {error:#}");
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        self.start_restore_sql_file(path, true, cx);
    }

    pub(super) fn start_restore_sql_file(
        &mut self,
        path: std::path::PathBuf,
        allow_unsafe: bool,
        cx: &mut Context<Self>,
    ) {
        if self.editor_transaction().is_open() {
            self.warn_about_transaction(cx);
            return;
        }
        let Some(active) = self.active.clone() else {
            *self.notice.lock() = "执行脚本前请先连接数据库".into();
            return;
        };
        if active.config.read_only {
            *self.notice.lock() = "只读连接无法恢复 SQL 文件".into();
            return;
        }
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock() = "请等待当前操作完成".into();
            return;
        }
        let driver = active.driver.clone();
        let kind = active.config.kind.clone();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let (progress_sender, mut progress_receiver) = tokio::sync::watch::channel(0_u64);
        let cancel = tokio_util::sync::CancellationToken::new();
        self.restore_cancel = Some(cancel.clone());
        let task = runtime.spawn(crate::restore::restore_sql_file(
            path.clone(),
            driver,
            kind,
            progress_sender,
            cancel,
            allow_unsafe,
        ));
        self.danger_pending = false;
        self.pending_restore_path = None;
        self.pending_sql = None;
        self.is_importing = true;
        let filename = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        *notice.lock() = format!("正在执行 {filename} · 0 条语句");
        cx.notify();
        cx.spawn(async move |this, cx| {
            tokio::pin!(task);
            let result = loop {
                tokio::select! {
                    result = &mut task => break result,
                    _ = cx.background_executor().timer(std::time::Duration::from_millis(150)) => {
                        let count = *progress_receiver.borrow_and_update();
                        if this.update(cx, |state, cx| {
                            if !state.restore_cancel.as_ref().is_some_and(|token| token.is_cancelled()) {
                                *notice.lock() = format!("正在执行 {filename} · {count} 条语句");
                            }
                            cx.notify();
                        }).is_err() {
                            return;
                        }
                    }
                }
            };
            let final_count = *progress_receiver.borrow();
            let status = match result {
                Ok(Ok(count)) => format!("已执行 {count} 条 SQL 语句 · {filename}"),
                Ok(Err(error)) => format!("执行中止，已完成 {final_count} 条语句 · {error:#}"),
                Err(error) => format!("SQL 文件执行失败 · {error}"),
            };
            let _ = this.update(cx, |state, cx| {
                state.is_importing = false;
                state.restore_cancel = None;
                // A script may have executed only partially. Reload metadata
                // even when a later statement failed or the user cancelled.
                if final_count > 0 {
                    state.invalidate_object_cache(true);
                    state.reload_catalog(false, cx);
                    if state.is_grid_tab() {
                        state.apply_filter(cx);
                    } else if state.query_tabs
                        .get(state.active_tab_index)
                        .is_some_and(|t| t.structure_context.is_some())
                    {
                        state.load_structure(cx);
                    }
                }
                *notice.lock() = status;
                cx.notify();
            });
        }).detach();
    }

    pub(super) fn write_database_dump(
        &mut self,
        destination: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.active.clone() else {
            *self.notice.lock() = "导出前请先连接数据库".into();
            return;
        };
        if matches!(
            active.config.kind.clone(),
            DatabaseKind::MongoDb | DatabaseKind::Redis
        ) {
            *self.notice.lock() = "MongoDB 和 Redis 暂不支持 SQL 备份".into();
            return;
        }
        let Some(cancel) = self.begin_export() else {
            return;
        };
        let was_cancelled = cancel.clone();
        let kind = active.config.kind.clone();
        let database = active.config.catalog_namespace().to_owned();
        let driver = active.driver.clone();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let mode = self.sql_dump_mode;
        *notice.lock() = "正在导出数据库备份…".into();
        self.watch_export_progress(cx, "正在导出数据库备份".into());
        let progress = self.export_progress.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    export::dump_database_sql(
                        driver.as_ref(),
                        kind,
                        &database,
                        mode,
                        destination,
                        cancel,
                        progress,
                    )
                    .await
                })
                .await;
            let completed = result
                .as_ref()
                .ok()
                .and_then(|r| r.as_ref().ok())
                .map(|(path, _, _)| path.clone());
            match result {
                Ok(Ok((path, tables, rows))) => {
                    *notice.lock() = format!(
                        "已导出 {tables} 个对象、{rows} 行 · {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    );
                }
                Ok(Err(error)) | Err(error) => {
                    *notice.lock() = if was_cancelled.is_cancelled() {
                        export_cancelled_notice("数据库导出", &error)
                    } else {
                        format!("导出 SQL 备份失败 · {error:#}")
                    }
                }
            }
            let _ = this.update(cx, |state, cx| {
                if completed.is_some() {
                    state.last_export = completed;
                }
                state.export_cancel = None;
                cx.notify();
            });
        })
        .detach();
    }
}
