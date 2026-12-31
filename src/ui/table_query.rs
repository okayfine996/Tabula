//! Filter, sort, page and refresh the active table.
use serde::{Deserialize, Serialize};

use super::*;
use crate::{
    db::{Column, schema::TableColumn},
    export::table_export_order,
    i18n::{tf, tr},
    state::QueryOutcome,
    studio::library::Library,
};

const MAX_SAVED_FILTERS: usize = 200;
/// How much of its filter a table profile shows as its name, in characters.
const MAX_PROFILE_NAME: usize = 60;

/// The beginning of a filter, with … when some of it is left out.
fn short_filter(filter: &str) -> String {
    let mut short: String = filter.chars().take(MAX_PROFILE_NAME).collect();
    if short.len() < filter.len() {
        short.push('…');
    }
    short
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct VisualCondition {
    #[serde(default)]
    pub or_connector: bool,
    pub expr: String,
}

/// A saved view of one table: filter, order and columns.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct FilterPreset {
    pub connection_id: String,
    pub table: String,
    pub name: String,
    #[serde(default)]
    pub raw_where: String,
    #[serde(default)]
    pub conditions: Vec<VisualCondition>,
    /// Missing in presets that older versions saved. Applying one of those keeps the layout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<TableLayout>,
}

/// Order and columns of a table profile.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct TableLayout {
    /// Columns with their direction. `true` is descending.
    #[serde(default)]
    pub order_by: Vec<(String, bool)>,
    #[serde(default)]
    pub hidden: BTreeSet<String>,
    #[serde(default)]
    pub frozen: BTreeSet<String>,
    #[serde(default)]
    pub widths: BTreeMap<String, f32>,
}

impl TableLayout {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Leaves out columns that the table no longer has. The filter of the profile still fails if
    /// it needs one of them, but the order must not add a second error.
    fn fitted(mut self, columns: &[TableColumn]) -> Self {
        let exists = |name: &String| columns.iter().any(|column| column.name == *name);
        self.order_by.retain(|(name, _)| exists(name));
        self.hidden.retain(exists);
        self.frozen.retain(exists);
        self.widths
            .retain(|name, width| exists(name) && width.is_finite());
        if self.hidden.len() >= columns.len() {
            self.hidden.clear();
        }
        self
    }

    /// One line that tells saved profiles apart.
    fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some((column, descending)) = self.order_by.first() {
            let arrow = if *descending { "↓" } else { "↑" };
            parts.push(format!("{column} {arrow}"));
        }
        for (names, text) in [
            (self.hidden.len(), tr("隐藏列")),
            (self.frozen.len(), tr("冻结列")),
            (self.widths.len(), tr("列宽")),
        ] {
            if names > 0 {
                parts.push(format!("{text} {names}"));
            }
        }
        parts.join(" · ")
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct SavedFilters {
    #[serde(default)]
    pub presets: Vec<FilterPreset>,
}

pub(super) fn load_saved_filters() -> SavedFilters {
    Library::local("filters.json")
        .and_then(|lib| lib.load::<SavedFilters>())
        .map(|snap| snap.data)
        .unwrap_or_default()
}

pub(super) fn save_filter_preset(preset: FilterPreset) -> anyhow::Result<SavedFilters> {
    let lib = Library::local("filters.json")?;
    let mut snap = lib.load::<SavedFilters>()?;
    snap.data.presets.retain(|p| {
        !(p.connection_id == preset.connection_id
            && p.table == preset.table
            && p.name == preset.name)
    });
    snap.data.presets.insert(0, preset);
    snap.data.presets.truncate(MAX_SAVED_FILTERS);
    let saved = lib.save(snap)?;
    Ok(saved.data)
}

pub(super) fn delete_filter_preset(
    connection_id: &str,
    table: &str,
    name: &str,
) -> anyhow::Result<SavedFilters> {
    let lib = Library::local("filters.json")?;
    let mut snap = lib.load::<SavedFilters>()?;
    snap.data
        .presets
        .retain(|p| !(p.connection_id == connection_id && p.table == table && p.name == name));
    let saved = lib.save(snap)?;
    Ok(saved.data)
}

pub(super) fn build_visual_condition_sql(
    kind: &DatabaseKind,
    column: &str,
    operator: &str,
    value: &str,
) -> Option<String> {
    let identifier = crate::db::quote_identifier(kind, column);
    let literal = |text: &str| crate::db::string_literal(kind, text);
    Some(match operator {
        "IS NULL" | "IS NOT NULL" => format!("{identifier} {operator}"),
        "IN" | "NOT IN" => {
            let values = value
                .split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(literal)
                .collect::<Vec<_>>();
            if values.is_empty() {
                return None;
            }
            format!("{identifier} {operator} ({})", values.join(", "))
        }
        "BETWEEN" => {
            let mut parts = if value.contains("..") {
                value.splitn(2, "..").collect::<Vec<_>>()
            } else {
                value.splitn(2, ',').collect::<Vec<_>>()
            }
            .into_iter()
            .map(str::trim)
            .filter(|v| !v.is_empty());
            let low = literal(parts.next()?);
            let high = literal(parts.next()?);
            format!("{identifier} BETWEEN {low} AND {high}")
        }
        _ if value.is_empty() => return None,
        "LIKE" | "NOT LIKE" => {
            format!("{identifier} {operator} {}", literal(&format!("%{value}%")))
        }
        _ => format!("{identifier} {operator} {}", literal(value)),
    })
}

pub(super) fn combine_visual_conditions(conditions: &[VisualCondition]) -> String {
    let mut out = String::new();
    for (i, cond) in conditions.iter().enumerate() {
        if i > 0 {
            out.push_str(if cond.or_connector { " OR " } else { " AND " });
        }
        out.push_str(&cond.expr);
    }
    out
}

pub(super) fn foreign_key_jump_target(
    schema: &TableSchema,
    columns: &[Column],
    row: &[DbValue],
    col: usize,
    kind: &DatabaseKind,
) -> Option<(String, Option<String>, String)> {
    let col_name = &columns.get(col)?.name;
    let fk = schema
        .foreign_keys
        .iter()
        .find(|fk| fk.column == *col_name)?;
    let group: Vec<_> = schema
        .foreign_keys
        .iter()
        .filter(|other| other.name == fk.name)
        .collect();
    let mut predicates = Vec::with_capacity(group.len());
    for part in group {
        let idx = columns.iter().position(|c| c.name == part.column)?;
        let val = row.get(idx)?;
        if matches!(val, DbValue::Null) {
            return None;
        }
        let target_col = crate::db::quote_identifier(kind, &part.referenced_column);
        let lit = crate::import::sql_literal(val, kind);
        predicates.push(format!("{target_col} = {lit}"));
    }
    Some((
        fk.referenced_table.clone(),
        fk.referenced_schema.clone(),
        predicates.join(" AND "),
    ))
}

fn has_columns_of(page: &QueryResultSet, schema: &TableSchema) -> bool {
    let shown = page.columns.iter().map(|column| &column.name);
    shown.eq(schema.columns.iter().map(|column| &column.name))
}

/// Appends the primary key to the requested order, so that a row keeps its page after an update.
fn add_key_order(order_by: &mut Vec<(String, bool)>, schema: &TableSchema) {
    for key in table_export_order(schema) {
        if order_by.iter().all(|(name, _)| *name != key.0) {
            order_by.push(key);
        }
    }
}

impl Workspace {
    /// Saves the current filter, order and columns as a profile of the table.
    pub(super) fn save_table_profile(
        &mut self,
        connection_id: String,
        table: String,
        cx: &mut Context<Self>,
    ) {
        let raw_where = self.fields.filter.read(cx).value().trim().to_owned();
        let conditions = self.visual_conditions.clone();
        let layout = TableLayout {
            order_by: self.order_by.clone(),
            hidden: self.hidden_columns.clone(),
            frozen: self.frozen_columns.clone(),
            widths: self.column_widths.clone(),
        };
        if raw_where.is_empty() && conditions.is_empty() && layout.is_empty() {
            *self.notice.lock() = tr("请先设置筛选、排序或列布局").into();
            cx.notify();
            return;
        }
        // Two profiles of a table with the same name would replace each other.
        let filter = [raw_where.clone(), combine_visual_conditions(&conditions)]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" AND ");
        let name = [short_filter(&filter), layout.summary()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        let saved = save_filter_preset(FilterPreset {
            connection_id,
            table,
            name: name.clone(),
            raw_where,
            conditions,
            layout: Some(layout),
        });
        *self.notice.lock() = match saved {
            Ok(_) => tf!("已保存表配置 · {name}", "Table profile saved · {name}"),
            Err(err) => tf!(
                "保存表配置失败 · {err}",
                "Could not save the table profile · {err}"
            ),
        };
        cx.notify();
    }

    pub(super) fn delete_table_profile(&mut self, profile: &FilterPreset, cx: &mut Context<Self>) {
        let name = &profile.name;
        let deleted = delete_filter_preset(&profile.connection_id, &profile.table, name);
        *self.notice.lock() = match deleted {
            Ok(_) => tf!("已删除表配置 · {name}", "Table profile deleted · {name}"),
            Err(err) => tf!(
                "删除表配置失败 · {err}",
                "Could not delete the table profile · {err}"
            ),
        };
        cx.notify();
    }

    pub(super) fn load_table_profile(
        &mut self,
        profile: &FilterPreset,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_grid_drafts() || self.editing_cell.is_some() {
            *self.notice.lock() = tr("筛选前请先提交或放弃表格修改").into();
            cx.notify();
            return;
        }
        self.fields.filter.update(cx, |input, cx| {
            input.set_value(profile.raw_where.clone(), w, cx);
        });
        self.visual_conditions = profile.conditions.clone();
        let columns = self
            .schema
            .lock()
            .as_ref()
            .map(|schema| schema.columns.clone());
        if let (Some(layout), Some(columns)) = (profile.layout.clone(), columns) {
            let layout = layout.fitted(&columns);
            self.order_by = layout.order_by;
            self.hidden_columns = layout.hidden;
            self.frozen_columns = layout.frozen;
            self.column_widths = layout.widths;
        }
        self.page_offset = 0;
        self.grid_total_rows = None;
        self.apply_filter(cx);
    }

    pub(super) fn filter_by_selected_cell(&mut self, exclude: bool, cx: &mut Context<Self>) {
        if self.grid_locked() || !self.grid_query {
            return;
        }
        let Some(pick) = self.selected_cell.clone() else {
            return;
        };
        let Some(result) = self.results.lock().get(self.selected_result).cloned() else {
            return;
        };
        let Some(col) = result.columns.get(pick.col) else {
            return;
        };
        let Some(val) = pick.values.values().get(pick.col) else {
            return;
        };
        let kind = self
            .session
            .active
            .as_ref()
            .map(|a| a.config.kind.clone())
            .unwrap_or_default();
        let ident = crate::db::quote_identifier(&kind, &col.name);
        let expr = if matches!(val, DbValue::Null) {
            if exclude {
                format!("{ident} IS NOT NULL")
            } else {
                format!("{ident} IS NULL")
            }
        } else {
            let lit = crate::import::sql_literal(val, &kind);
            if exclude {
                format!("{ident} != {lit}")
            } else {
                format!("{ident} = {lit}")
            }
        };
        self.visual_conditions.push(VisualCondition {
            or_connector: false,
            expr,
        });
        self.page_offset = 0;
        self.grid_total_rows = None;
        self.apply_filter(cx);
    }

    pub(super) fn jump_to_foreign_key(
        &mut self,
        table: String,
        schema: Option<String>,
        where_clause: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.session.active.clone() else {
            return;
        };
        let req = crate::db::PageQueryRequest {
            table: table.clone(),
            schema,
            limit: self.page_size,
            offset: 0,
            order_by: Vec::new(),
            where_clause: Some(where_clause.clone()),
        };
        let sql = active.config.kind.page_statement(&req);
        self.open_data_grid_tab(&table, sql, window, cx);
        self.fields
            .filter
            .update(cx, |input, cx| input.set_value(where_clause, window, cx));
        self.visual_conditions.clear();
        self.page_offset = 0;
        self.grid_total_rows = None;
        self.apply_filter(cx);
    }

    pub(super) fn has_grid_filters(&self, cx: &App) -> bool {
        !self.visual_conditions.is_empty() || !self.fields.filter.read(cx).value().trim().is_empty()
    }

    pub(super) fn clear_grid_filters(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.grid_locked() {
            return;
        }
        let filter = &self.fields.filter;
        filter.update(cx, |filter, cx| filter.set_value("", w, cx));
        self.visual_conditions.clear();
        self.page_offset = 0;
        self.apply_filter(cx);
    }

    /// Opens or closes the row that builds a condition. It starts with the selected column.
    pub(super) fn toggle_conditions(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.grid_conditions_open = !self.grid_conditions_open;
        self.condition_incomplete = false;
        if self.grid_conditions_open {
            if let Some(pick) = &self.selected_cell {
                self.condition_column = pick.columns.get(pick.col).cloned();
            }
            self.focus_condition_value(w, cx);
        }
        cx.notify();
    }

    fn focus_condition_value(&self, w: &mut Window, cx: &mut Context<Self>) {
        let value = &self.fields.condition_value;
        w.focus(value.read(cx).presentation().focus_handle(), cx);
    }

    pub(super) fn add_visual_condition(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.session.is_running
            || self.is_importing
            || self.session.export_cancel.is_some()
            || self.has_grid_drafts()
        {
            *self.notice.lock() = tr("筛选前请完成当前操作并处理表格修改").into();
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
            .session
            .active
            .as_ref()
            .map(|active| active.config.kind.clone())
            .unwrap_or_default();
        let value = self.fields.condition_value.read(cx).value().to_string();
        let Some(condition) = build_visual_condition_sql(&kind, &column, operator, &value) else {
            self.condition_incomplete = true;
            self.focus_condition_value(w, cx);
            cx.notify();
            return;
        };
        self.condition_incomplete = false;
        let field = &self.fields.condition_value;
        field.update(cx, |field, cx| field.set_value("", w, cx));
        self.visual_conditions.push(VisualCondition {
            or_connector: false,
            expr: condition,
        });
        self.page_offset = 0;
        self.grid_total_rows = None;
        self.apply_filter(cx);
    }

    /// Loads the open table or structure again after something changed it, and shows how that
    /// went.
    pub(super) fn refresh_after(&mut self, outcome: String, cx: &mut Context<Self>) {
        self.notice.lock().clear();
        if self.is_grid_tab() {
            self.apply_filter(cx);
        } else if self
            .query_tabs
            .get(self.active_tab_index)
            .is_some_and(|tab| tab.structure_context.is_some())
        {
            self.load_structure(cx);
        }
        *self.notice.lock() = outcome;
        cx.notify();
    }

    /// Shows the page of the open table that the filter selects. A message that appears while it
    /// loads stays, because it is newer.
    pub(super) fn apply_filter(&mut self, cx: &mut Context<Self>) {
        if self.session.is_running || self.is_importing || self.session.export_cancel.is_some() {
            *self.notice.lock() = tr("请等待当前操作完成").into();
            cx.notify();
            return;
        }
        if self.has_grid_drafts() || self.editing_cell.is_some() {
            *self.notice.lock() = tr("筛选前请先提交或放弃表格修改").into();
            cx.notify();
            return;
        }
        let (Some(active), Some(table), filter) = (
            self.session.active.clone(),
            self.selected_table.lock().clone(),
            self.fields.filter.read(cx).value().to_string(),
        ) else {
            *self.notice.lock() = tr("请先选择要筛选的表").into();
            return;
        };
        let Some(raw_filter) = strip_where_keyword(&filter) else {
            *self.notice.lock() = tr("请在 WHERE 后输入条件").into();
            cx.notify();
            return;
        };
        let raw_filter = raw_filter.to_owned();
        let visual_filter = combine_visual_conditions(&self.visual_conditions);
        let where_clause = match (raw_filter.is_empty(), visual_filter.is_empty()) {
            (true, true) => String::new(),
            (false, true) => raw_filter,
            (true, false) => visual_filter,
            (false, false) => format!("({raw_filter}) AND ({visual_filter})"),
        };
        if let Err(error) =
            crate::db::sql_splitter::validate_where_fragment(&where_clause, &active.config.kind)
        {
            *self.notice.lock() = tf!("筛选条件无效 · {error}", "Invalid filter · {error}");
            cx.notify();
            return;
        }
        if let Some(tab) = self.query_tabs.get_mut(self.active_tab_index) {
            // A new result page invalidates absolute row indices and all old values.
            tab.edit_history.clear();
            if let Some(grid) = &mut tab.grid_context {
                grid.session.awaiting_refresh = false;
            }
        }
        self.schedule_layout_save(cx);
        self.grid_query = false;
        self.clear_cell_selection();
        let results = self.results.clone();
        let output = self.output.clone();
        output.lock().clear();
        results.lock().clear();
        self.grid_vertical_scroll
            .scroll_to_item(0, ScrollStrategy::Top);
        let notice = self.notice.clone();
        let earlier_notice = notice.lock().clone();
        let offset = self.page_offset;
        let page_size = self.page_size;
        let estimate_count = self.estimated_count;
        let order_by = self.order_by.clone();
        let connection = active.config.name.clone();
        let kind = active.config.kind.clone();
        let driver = active.driver.clone();
        let database = active.config.catalog_namespace().to_owned();
        let history_database = history_database_name(&active.config);
        let known_schema = self
            .schema
            .lock()
            .clone()
            .filter(|schema| schema.name == table);
        let stable_order = kind.commands().is_none();
        let completion_provider = self.session.completion_provider.clone();
        let state = self.state.clone();
        let runtime = self.runtime.clone();
        let request_revision = self
            .grid_request_revision
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let latest_request_revision = self.grid_request_revision.clone();
        cx.spawn(async move |this, cx| {
            let mut request = crate::db::PageQueryRequest {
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
            let fallback_sql = kind.page_statement(&request);
            let page_kind = kind.clone();
            let count_sql = kind.count_statement(&table, request.where_clause.as_deref());
            let count_filter = request.where_clause.clone();
            let table_name = table.clone();
            let database_result = runtime
                .run(async move {
                    let mut loaded_schema = if known_schema.is_none() {
                        driver.describe_table(&database, &table_name).await.ok()
                    } else {
                        None
                    };
                    if stable_order
                        && let Some(schema) = loaded_schema.as_ref().or(known_schema.as_ref())
                    {
                        add_key_order(&mut request.order_by, schema);
                    }
                    let page_sql = page_kind.page_statement(&request);
                    let started = std::time::Instant::now();
                    let mut page = driver.query_page(request).await;
                    let mut page_has_more = false;
                    if estimate_count && let Ok(page) = &mut page {
                        page_has_more = page.rows.len() > page_size as usize;
                        if page_has_more {
                            Arc::make_mut(&mut page.rows).truncate(page_size as usize);
                        }
                    }
                    let page_elapsed = started.elapsed().as_millis() as u64;
                    // Another client can alter the table while it is open here.
                    if stable_order
                        && let (Ok(page), Some(schema)) = (&page, &known_schema)
                        && !has_columns_of(page, schema)
                    {
                        loaded_schema = driver.describe_table(&database, &table_name).await.ok();
                    }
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
                        loaded_schema,
                        page_elapsed,
                        count_elapsed,
                        page_has_more,
                        page_sql,
                    )
                })
                .await;
            let page_sql = database_result
                .as_ref()
                .map_or(fallback_sql, |result| result.6.clone());
            let loaded_schema = database_result
                .as_ref()
                .ok()
                .and_then(|result| result.2.clone());
            if latest_request_revision.load(Ordering::Relaxed) != request_revision {
                return;
            }
            if let Ok((_, _, Some(schema), ..)) = &database_result {
                completion_provider.cache_schema(schema);
            }
            let mut loaded_grid = false;
            let mut page = None;
            let status;
            let metrics;
            let mut total_rows = None;
            let mut grid_has_more = false;
            match database_result {
                Ok((Ok(result), Some(total), _, page_elapsed, count_elapsed, page_has_more, _)) => {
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
                    let record_count = async |outcome| {
                        if let Some(sql) = &count_sql {
                            let _ = state
                                .record_query(
                                    &runtime,
                                    &connection,
                                    &history_database,
                                    sql,
                                    count_elapsed,
                                    outcome,
                                )
                                .await;
                        }
                    };
                    grid_has_more = page_has_more;
                    match total {
                        Ok(Some((total, estimated))) => {
                            total_rows = Some(total);
                            if !estimated {
                                grid_has_more = offset.saturating_add(count as u64) < total;
                                record_count(QueryOutcome::Success(total)).await;
                            }
                            status = String::new();
                        }
                        Ok(None) => status = String::new(),
                        Err(error) => {
                            record_count(QueryOutcome::Failed).await;
                            status = tf!(
                                "{table} · 已加载 {count} 行，统计失败 · {error}",
                                "{table} · {count} rows loaded, count failed · {error}"
                            );
                        }
                    }
                    page = Some(result);
                    metrics = duration_label(page_elapsed);
                }
                Ok((Err(e), _, _, page_elapsed, ..)) => {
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
                    metrics = error_text(&e);
                    status = tf!("查询失败 · {e}", "Query failed · {e}");
                }
                Ok((Ok(result), None, _, page_elapsed, _, page_has_more, _)) => {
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
                    status = tr("无法统计筛选后的总行数").into();
                    loaded_grid = true;
                }
                Err(error) => {
                    metrics = error_text(&error);
                    status = tf!("查询失败 · {error}", "Query failed · {error}");
                }
            };
            // Recording history yields to other requests. Commit the page,
            // counts and status together only if this is still the latest request.
            let _ = this.update(cx, |s, cx| {
                if latest_request_revision.load(Ordering::Relaxed) != request_revision {
                    return;
                }
                {
                    let mut notice = notice.lock();
                    if *notice == earlier_notice {
                        *notice = status;
                    }
                }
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

    /// Shows what a tool wrote to the open table. Unsaved edits stay, so the grid then keeps its
    /// rows until the next refresh.
    pub(super) fn reload_page(&mut self, cx: &mut Context<Self>) {
        let busy =
            self.session.is_running || self.is_importing || self.session.export_cancel.is_some();
        if !busy && !self.has_grid_drafts() && self.editing_cell.is_none() {
            self.apply_filter(cx);
        }
    }

    pub(super) fn change_page(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.grid_query {
            *self.notice.lock() = tr("请先打开表数据").into();
            cx.notify();
            return;
        }
        if self.session.is_running || self.is_importing || self.session.export_cancel.is_some() {
            *self.notice.lock() = tr("请等待当前操作完成后再翻页").into();
            cx.notify();
            return;
        }
        if self.has_grid_drafts() || self.editing_cell.is_some() {
            *self.notice.lock() = tr("翻页前请先提交或放弃表格修改").into();
            cx.notify();
            return;
        }
        if forward && !self.grid_has_more {
            *self.notice.lock() = tr("已到最后一页").into();
            cx.notify();
            return;
        }
        let size = u64::from(self.page_size);
        self.page_offset = if forward {
            self.page_offset.saturating_add(size)
        } else {
            self.page_offset.saturating_sub(size)
        };
        self.apply_filter(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FilterPreset, MAX_PROFILE_NAME, TableLayout, VisualCondition, add_key_order,
        build_visual_condition_sql, combine_visual_conditions, foreign_key_jump_target,
        short_filter,
    };
    use crate::{
        config::connection::DatabaseKind,
        db::{
            Column,
            schema::{ForeignKeySchema, TableColumn, TableSchema},
            value::DbValue,
        },
    };

    #[test]
    fn test_should_shorten_only_long_filters_in_profile_names() {
        assert_eq!(short_filter("a > 1"), "a > 1");
        let long = "灯".repeat(MAX_PROFILE_NAME + 1);
        let short = short_filter(&long);
        assert_eq!(short.chars().count(), MAX_PROFILE_NAME + 1);
        assert!(short.ends_with('…'));
    }

    #[test]
    fn test_should_page_in_the_order_of_the_primary_key() -> anyhow::Result<()> {
        let schema: TableSchema = serde_json::from_value(serde_json::json!({
            "name": "t",
            "ddl": "",
            "columns": [
                {"name": "id", "data_type": "int", "nullable": false, "default_value": null,
                 "primary_key": true},
                {"name": "city", "data_type": "text", "nullable": true, "default_value": null,
                 "primary_key": false},
            ],
        }))?;
        let mut order = vec![("city".to_owned(), true)];
        add_key_order(&mut order, &schema);
        assert_eq!(order, [("city".into(), true), ("id".into(), false)]);
        let mut order = vec![("id".to_owned(), true)];
        add_key_order(&mut order, &schema);
        assert_eq!(order, [("id".into(), true)]);
        Ok(())
    }

    #[test]
    fn test_should_fit_a_table_profile_to_the_columns_that_are_left() -> anyhow::Result<()> {
        let old: FilterPreset =
            serde_json::from_str(r#"{"connection_id":"c","table":"t","name":"n"}"#)?;
        assert_eq!(old.layout, None);
        let names = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect();
        let layout = TableLayout {
            order_by: vec![("gone".into(), false), ("city".into(), true)],
            hidden: names(&["id", "gone"]),
            frozen: names(&["city"]),
            widths: [("gone".to_owned(), 90.), ("city".to_owned(), 120.)].into(),
        };
        let saved = serde_json::to_string(&layout)?;
        assert_eq!(serde_json::from_str::<TableLayout>(&saved)?, layout);
        assert!(layout.summary().starts_with("gone ↑ · "));
        let column = |name: &str| TableColumn {
            name: name.into(),
            data_type: "TEXT".into(),
            nullable: true,
            default_value: None,
            primary_key: false,
            extra: String::new(),
            comment: None,
        };
        let fitted = layout.clone().fitted(&["id", "city"].map(column));
        assert_eq!(fitted.order_by, [("city".to_owned(), true)]);
        assert_eq!(fitted.hidden, names(&["id"]));
        assert_eq!(fitted.widths.len(), 1);
        assert!(layout.fitted(&[column("id")]).hidden.is_empty());
        Ok(())
    }

    #[test]
    fn test_should_escape_backslashes_in_visual_filters() {
        let attack = r"\' OR 1=1 --";
        for kind in [
            DatabaseKind::Mysql,
            DatabaseKind::MariaDb,
            DatabaseKind::Clickhouse,
            DatabaseKind::Snowflake,
        ] {
            let column = crate::db::quote_identifier(&kind, "c");
            for (operator, value, expected) in [
                ("=", attack, r"= '\\'' OR 1=1 --'"),
                ("LIKE", attack, r"LIKE '%\\'' OR 1=1 --%'"),
                ("IN", r"a\,b", r"IN ('a\\', 'b')"),
                ("BETWEEN", r"a\..b\", r"BETWEEN 'a\\' AND 'b\\'"),
            ] {
                assert_eq!(
                    build_visual_condition_sql(&kind, "c", operator, value),
                    Some(format!("{column} {expected}")),
                    "{kind:?}"
                );
            }
        }
    }

    #[test]
    fn test_should_build_and_combine_visual_filter_conditions() {
        let sq = &DatabaseKind::Sqlite;
        assert_eq!(
            build_visual_condition_sql(sq, "status", "NOT IN", "cancelled, refunded"),
            Some("\"status\" NOT IN ('cancelled', 'refunded')".into())
        );
        assert_eq!(
            build_visual_condition_sql(sq, "amount", "BETWEEN", "10, 500"),
            Some("\"amount\" BETWEEN '10' AND '500'".into())
        );
        assert_eq!(
            build_visual_condition_sql(sq, "note", "NOT LIKE", "test's"),
            Some("\"note\" NOT LIKE '%test''s%'".into())
        );
        assert_eq!(
            build_visual_condition_sql(sq, "deleted_at", "IS NULL", ""),
            Some("\"deleted_at\" IS NULL".into())
        );
        let combined = combine_visual_conditions(&[
            VisualCondition {
                or_connector: false,
                expr: "\"a\" = '1'".into(),
            },
            VisualCondition {
                or_connector: true,
                expr: "\"b\" = '2'".into(),
            },
        ]);
        assert_eq!(combined, "\"a\" = '1' OR \"b\" = '2'");
    }

    #[test]
    fn test_should_build_single_and_composite_fk_jump_clauses() {
        let schema = TableSchema {
            name: "order_items".into(),
            columns: Vec::new(),
            indexes: Vec::new(),
            foreign_keys: vec![
                ForeignKeySchema {
                    name: "fk_order".into(),
                    column: "order_id".into(),
                    referenced_table: "orders".into(),
                    referenced_schema: None,
                    referenced_column: "id".into(),
                    on_update: "NO ACTION".into(),
                    on_delete: "NO ACTION".into(),
                },
                ForeignKeySchema {
                    name: "fk_comp".into(),
                    column: "tenant".into(),
                    referenced_table: "products".into(),
                    referenced_schema: Some("shop".into()),
                    referenced_column: "tenant_id".into(),
                    on_update: "NO ACTION".into(),
                    on_delete: "NO ACTION".into(),
                },
                ForeignKeySchema {
                    name: "fk_comp".into(),
                    column: "sku".into(),
                    referenced_table: "products".into(),
                    referenced_schema: Some("shop".into()),
                    referenced_column: "code".into(),
                    on_update: "NO ACTION".into(),
                    on_delete: "NO ACTION".into(),
                },
            ],
            ddl: String::new(),
        };
        let cols = vec![
            Column {
                name: "order_id".into(),
            },
            Column {
                name: "tenant".into(),
            },
            Column { name: "sku".into() },
        ];
        let row = vec![
            DbValue::Int(42),
            DbValue::Text("us".into()),
            DbValue::Text("A1".into()),
        ];
        assert_eq!(
            foreign_key_jump_target(&schema, &cols, &row, 0, &DatabaseKind::Sqlite),
            Some(("orders".into(), None, "\"id\" = 42".into()))
        );
        assert_eq!(
            foreign_key_jump_target(&schema, &cols, &row, 1, &DatabaseKind::Postgres),
            Some((
                "products".into(),
                Some("shop".into()),
                "\"tenant_id\" = 'us' AND \"code\" = 'A1'".into()
            ))
        );
        let null_row = vec![DbValue::Null, DbValue::Text("us".into()), DbValue::Null];
        assert_eq!(
            foreign_key_jump_target(&schema, &cols, &null_row, 0, &DatabaseKind::Sqlite),
            None
        );
    }
}
