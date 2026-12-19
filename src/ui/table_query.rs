//! Filter, sort, page and refresh the active table.
use super::*;
use crate::state::QueryOutcome;

impl Workspace {
    pub(super) fn add_visual_condition(&mut self, cx: &mut Context<Self>) {
        if self.is_running
            || self.is_importing
            || self.export_cancel.is_some()
            || self.has_grid_drafts()
        {
            *self.notice.lock() = "筛选前请完成当前操作并处理表格修改".into();
            cx.notify();
            return;
        }
        let columns = self
            .results
            .lock()
            .get(self.selected_result)
            .map(|result| {
                result
                    .columns
                    .iter()
                    .map(|column| column.name.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let Some(column) = self
            .condition_column
            .clone()
            .filter(|value| columns.contains(value))
            .or_else(|| columns.first().cloned())
        else {
            return;
        };
        let operator = grid::OPERATORS[self.condition_operator % grid::OPERATORS.len()];
        let kind = self
            .active
            .as_ref()
            .map(|active| active.config.kind.clone())
            .unwrap_or(DatabaseKind::Sqlite);
        let identifier = crate::db::quote_identifier(&kind, &column);
        let value = self.fields.condition_value.read(cx).value().to_string();
        let escaped = value.replace('\'', "''");
        let condition = match operator {
            "IS NULL" | "IS NOT NULL" => format!("{identifier} {operator}"),
            "IN" => {
                let values = value
                    .split(',')
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(|value| format!("'{}'", value.replace('\'', "''")))
                    .collect::<Vec<_>>();
                if values.is_empty() {
                    return;
                }
                format!("{identifier} IN ({})", values.join(", "))
            }
            _ if value.is_empty() => return,
            "LIKE" => format!("{identifier} LIKE '%{escaped}%'"),
            _ => format!("{identifier} {operator} '{escaped}'"),
        };
        self.visual_conditions.push(condition);
        self.page_offset = 0;
        self.grid_total_rows = None;
        self.apply_filter(cx);
    }

    pub(super) fn apply_filter(&mut self, cx: &mut Context<Self>) {
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock() = "请等待当前操作完成".into();
            cx.notify();
            return;
        }
        if self.has_grid_drafts() || self.editing_cell.is_some() {
            *self.notice.lock() = "筛选前请先提交或放弃表格修改".into();
            cx.notify();
            return;
        }
        let (Some(active), Some(table), filter) = (
            self.active.clone(),
            self.selected_table.lock().clone(),
            self.fields.filter.read(cx).value().to_string(),
        ) else {
            *self.notice.lock() = "请先选择要筛选的表".into();
            return;
        };
        let Some(raw_filter) = strip_where_keyword(&filter) else {
            *self.notice.lock() = "请在 WHERE 后输入条件".into();
            cx.notify();
            return;
        };
        let raw_filter = raw_filter.to_owned();
        let visual_filter = self.visual_conditions.join(" AND ");
        let where_clause = match (raw_filter.is_empty(), visual_filter.is_empty()) {
            (true, true) => String::new(),
            (false, true) => raw_filter,
            (true, false) => visual_filter,
            (false, false) => format!("({raw_filter}) AND ({visual_filter})"),
        };
        if let Err(error) =
            crate::db::sql_splitter::validate_where_fragment(&where_clause, &active.config.kind)
        {
            *self.notice.lock() = format!("筛选条件无效 · {error}");
            cx.notify();
            return;
        }
        if let Some(tab) = self.query_tabs.get_mut(self.active_tab_index) {
            // A new result page invalidates absolute row indices and all old values.
            tab.edit_history.clear();
        }
        self.grid_query = false;
        self.clear_cell_selection();
        let results = self.results.clone();
        let output = self.output.clone();
        output.lock().clear();
        results.lock().clear();
        self.grid_vertical_scroll
            .scroll_to_item(0, ScrollStrategy::Top);
        let notice = self.notice.clone();
        let offset = self.page_offset;
        let page_size = self.page_size;
        let estimate_count = self.estimated_count;
        let order_by = self.order_by.clone();
        let connection = active.config.name.clone();
        let kind = active.config.kind.clone();
        let driver = active.driver.clone();
        let database = active.config.catalog_namespace().to_owned();
        let history_database = history_database_name(&active.config);
        let needs_schema = self
            .schema
            .lock()
            .as_ref()
            .is_none_or(|schema| schema.name != table);
        let completion_provider = self.completion_provider.clone();
        let state = self.state.clone();
        let runtime = self.runtime.clone();
        let request_revision = self
            .grid_request_revision
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let latest_request_revision = self.grid_request_revision.clone();
        cx.spawn(async move |this, cx| {
            let request = crate::db::PageQueryRequest {
                table: table.clone(),
                schema: None,
                limit: if estimate_count {
                    page_size.saturating_add(1)
                } else {
                    page_size
                },
                offset,
                order_by,
                where_clause: if where_clause.is_empty() {
                    None
                } else {
                    Some(where_clause.clone())
                },
            };
            let page_sql = crate::db::page_query_sql(&kind, &request);
            let count_sql =
                crate::db::count_query_sql(&kind, &table, request.where_clause.as_deref());
            let count_filter = request.where_clause.clone();
            let table_name = table.clone();
            let database_result = runtime
                .run(async move {
                    let schema_future = async {
                        if needs_schema {
                            driver.describe_table(&database, &table_name).await.ok()
                        } else {
                            None
                        }
                    };
                    let page_future = async {
                        let started = std::time::Instant::now();
                        let mut result = driver.query_page(request).await;
                        let mut has_more = false;
                        if estimate_count && let Ok(result) = &mut result {
                            has_more = result.rows.len() > page_size as usize;
                            if has_more {
                                Arc::make_mut(&mut result.rows).truncate(page_size as usize);
                            }
                        }
                        (result, has_more, started.elapsed().as_millis() as u64)
                    };
                    let ((page, page_has_more, page_elapsed), completion_schema) =
                        tokio::join!(page_future, schema_future);
                    let count_started = std::time::Instant::now();
                    let total = if page.is_ok() {
                        Some(if estimate_count {
                            if count_filter.is_some() {
                                Ok(None)
                            } else {
                                match driver.estimate_rows(&table_name).await {
                                    Ok(Some(count)) => Ok(Some((count, true))),
                                    Ok(None) | Err(_) => Ok(None),
                                }
                            }
                        } else {
                            driver
                                .count_rows(&table_name, count_filter.as_deref())
                                .await
                                .map(|count| Some((count, false)))
                        })
                    } else {
                        None
                    };
                    let count_elapsed = count_started.elapsed().as_millis() as u64;
                    (
                        page,
                        total,
                        completion_schema,
                        page_elapsed,
                        count_elapsed,
                        page_has_more,
                    )
                })
                .await;
            let loaded_schema = database_result
                .as_ref()
                .ok()
                .and_then(|result| result.2.clone());
            if latest_request_revision.load(Ordering::Relaxed) != request_revision {
                return;
            }
            if let Ok((_, _, Some(schema), _, _, _)) = &database_result {
                completion_provider.cache_schema(schema);
            }
            let mut loaded_grid = false;
            let mut page = None;
            let status;
            let metrics;
            let mut total_rows = None;
            let mut grid_has_more = false;
            match database_result {
                Ok((Ok(result), Some(total), _, page_elapsed, count_elapsed, page_has_more)) => {
                    loaded_grid = true;
                    let count = result.rows.len();
                    let _ = state
                        .record_query(
                            &runtime,
                            &connection,
                            &history_database,
                            &page_sql,
                            page_elapsed,
                            QueryOutcome::Success(count as u64),
                        )
                        .await;
                    grid_has_more = page_has_more;
                    match total {
                        Ok(Some((total, estimated))) => {
                            total_rows = Some(total);
                            if !estimated {
                                grid_has_more = offset.saturating_add(count as u64) < total;
                                let _ = state
                                    .record_query(
                                        &runtime,
                                        &connection,
                                        &history_database,
                                        &count_sql,
                                        count_elapsed,
                                        QueryOutcome::Success(total),
                                    )
                                    .await;
                            }
                            status = String::new();
                        }
                        Ok(None) => status = String::new(),
                        Err(error) => {
                            let _ = state
                                .record_query(
                                    &runtime,
                                    &connection,
                                    &history_database,
                                    &count_sql,
                                    count_elapsed,
                                    QueryOutcome::Failed,
                                )
                                .await;
                            status = format!("{table} · 已加载 {count} 行，统计失败 · {error}");
                        }
                    }
                    page = Some(result);
                    metrics = duration_label(page_elapsed);
                }
                Ok((Err(e), _, _, page_elapsed, _, _)) => {
                    let _ = state
                        .record_query(
                            &runtime,
                            &connection,
                            &history_database,
                            &page_sql,
                            page_elapsed,
                            QueryOutcome::Failed,
                        )
                        .await;
                    metrics = format!("{e:#}");
                    status = format!("查询失败 · {e}");
                }
                Ok((Ok(result), None, _, page_elapsed, _, page_has_more)) => {
                    let returned_rows = result.rows.len() as u64;
                    page = Some(result);
                    metrics = duration_label(page_elapsed);
                    grid_has_more = page_has_more;
                    let _ = state
                        .record_query(
                            &runtime,
                            &connection,
                            &history_database,
                            &page_sql,
                            page_elapsed,
                            QueryOutcome::Success(returned_rows),
                        )
                        .await;
                    status = "无法统计筛选后的总行数".into();
                    loaded_grid = true;
                }
                Err(error) => {
                    metrics = format!("{error:#}");
                    status = format!("查询失败 · {error}");
                }
            };
            // Recording history yields to other requests. Commit the page,
            // counts and status together only if this is still the latest request.
            let _ = this.update(cx, |s, cx| {
                if latest_request_revision.load(Ordering::Relaxed) != request_revision {
                    return;
                }
                *notice.lock() = status;
                *output.lock() = metrics;
                *results.lock() = page.into_iter().collect();
                if let Some(schema) = loaded_schema
                    && s.selected_table.lock().as_deref() == Some(schema.name.as_str())
                {
                    *s.schema.lock() = Some(schema);
                }
                if let Some(index) = s
                    .query_tabs
                    .iter()
                    .position(|tab| Arc::ptr_eq(&tab.results, &results))
                {
                    s.invalidate_plugin_rows();
                    s.query_tabs[index].selected_result = 0;
                    if let Some(context) = &mut s.query_tabs[index].grid_context {
                        context.session.loaded = loaded_grid;
                        context.session.page_offset = offset;
                        context.session.grid_total_rows = total_rows;
                        context.session.grid_has_more = grid_has_more;
                        context.session.estimated_count = estimate_count;
                    }
                    if index == s.active_tab_index {
                        s.selected_result = 0;
                        s.show_messages = false;
                        s.grid_query = loaded_grid;
                        s.grid_total_rows = total_rows;
                        s.grid_has_more = grid_has_more;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn change_page(&mut self, delta: i8, cx: &mut Context<Self>) {
        if !self.grid_query {
            *self.notice.lock() = "请先打开表数据".into();
            cx.notify();
            return;
        }
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock() = "请等待当前操作完成后再翻页".into();
            cx.notify();
            return;
        }
        if self.has_grid_drafts() || self.editing_cell.is_some() {
            *self.notice.lock() = "翻页前请先提交或放弃表格修改".into();
            cx.notify();
            return;
        }
        if delta > 0 && !self.grid_has_more {
            *self.notice.lock() = "已到最后一页".into();
            cx.notify();
            return;
        }
        if delta < 0 {
            self.page_offset = self.page_offset.saturating_sub(self.page_size as u64)
        } else {
            self.page_offset = self.page_offset.saturating_add(self.page_size as u64)
        }
        self.apply_filter(cx)
    }
}
