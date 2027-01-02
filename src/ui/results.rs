use std::{ops::RangeInclusive, sync::Weak};

use gpui_kit::component::{ActiveTheme as _, Side, input as input_action, tooltip::Tooltip};

use super::{pinned::pinned, preferences::colors::Family, *};
use crate::i18n::{by_locale, count_text, tf, tr};

mod tools;

// Below this width the result actions share one overflow menu with Pin.
const COMPACT_RESULT_WIDTH: f32 = 400.;
const GUTTER: f32 = 46.;
/// Header labels and values share a text edge, independent of the resize target.
const CELL_INSET: Rems = rems(0.6875);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Message {
    Cancelled,
    Failed,
    Pending,
    Completed,
    ReadFailed,
    AffectedRows,
}

impl Message {
    fn heading(self) -> (I, Rgba, &'static str) {
        match self {
            Self::Cancelled => (I::Ban, muted(), tr("已取消查询")),
            Self::Failed => (I::CircleAlert, danger(), tr("查询失败")),
            Self::Pending => (I::SquareTerminal, muted(), tr("执行消息")),
            Self::Completed => (I::CircleCheck, good(), tr("执行完成")),
            Self::ReadFailed => (I::CircleAlert, danger(), tr("无法读取数据")),
            Self::AffectedRows => (I::CircleCheck, good(), tr("执行成功")),
        }
    }
}

fn result_tab_label(
    id: (&'static str, EntityId),
    icon: I,
    label: &'static str,
    compact: bool,
) -> Tab {
    let tab = Tab::new().aria_label(label);
    if compact {
        tab.child(
            row()
                .id(id)
                .h_full()
                .justify_center()
                .child(glyph(icon, 14.))
                .tooltip(move |w, cx| Tooltip::new(label).build(w, cx)),
        )
    } else {
        tab.prefix(glyph(icon, 14.)).label(label)
    }
}

/// The width of the row numbers. Results with more than 99,999 rows need more than the usual space.
fn gutter(rows: usize) -> f32 {
    let digits = rows.max(1).ilog10() + 1;
    (digits as f32 * 6.7 + 12.).max(GUTTER)
}
const HEADER: f32 = 32.;

/// Enough room for the tabs, column names and one complete data row.
pub(super) fn minimum_result_height(row_height: u8) -> f32 {
    f32::from(TAB_STRIP_HEIGHT) + HEADER + f32::from(row_height)
}

// Result sets may have repeated aliases (e.g. SELECT a.id, b.id). Only
// decorate a shallow UI copy. SQL, exports and clipboard headers retain the
// original names. Never steal an existing alias such as "id (2)".
pub(super) fn for_display(mut data: QueryResultSet) -> QueryResultSet {
    let mut taken = data
        .columns
        .iter()
        .map(|col| col.name.as_str())
        .collect::<std::collections::HashSet<_>>();
    if taken.len() == data.columns.len() {
        return data;
    }
    let mut used = taken
        .drain()
        .map(str::to_owned)
        .collect::<std::collections::HashSet<_>>();
    let mut occurrences = HashMap::new();
    for col in &mut data.columns {
        let suffix = occurrences.entry(col.name.clone()).or_insert(0usize);
        *suffix += 1;
        if *suffix == 1 {
            continue;
        }
        loop {
            let candidate = format!("{} ({})", col.name, *suffix);
            if used.insert(candidate.clone()) {
                col.name = candidate;
                break;
            }
            *suffix += 1;
        }
    }
    data
}

pub(super) fn column_order(
    columns: &[crate::db::Column],
    hidden: &BTreeSet<String>,
    pinned: &BTreeSet<String>,
) -> Vec<usize> {
    let (mut first, rest): (Vec<_>, Vec<_>) = (0..columns.len())
        .filter(|&i| !hidden.contains(&columns[i].name))
        .partition(|&i| pinned.contains(&columns[i].name));
    first.extend(rest);
    first
}

#[derive(Clone, Debug)]
pub(super) struct GridRange {
    pub(super) first: usize,
    pub(super) last: usize,
    pub(super) columns: Vec<usize>,
}

/// A tab remembers coordinates, never the contents of an old page. The
/// allocation identifies the exact result even if a refresh has the same shape.
#[derive(Debug)]
pub(super) struct SavedSelection {
    rows: Weak<Vec<Vec<DbValue>>>,
    result: usize,
    page: Option<u64>,
    range: GridRange,
    anchor: Option<(usize, usize)>,
    cursor: Option<(usize, usize)>,
}

/// Project a range onto the current column order once per grid. Pinning
/// a column can split an existing selection into several visible runs.
#[derive(Debug)]
struct SelectionOutline {
    rows: RangeInclusive<usize>,
    columns: HashMap<usize, Edges<bool>>,
}

impl SelectionOutline {
    fn new(range: &GridRange, order: &[usize]) -> Self {
        let mut columns: HashMap<_, _> = range
            .columns
            .iter()
            .map(|&index| {
                (
                    index,
                    Edges {
                        left: true,
                        right: true,
                        ..Edges::default()
                    },
                )
            })
            .collect();
        let mut previous = None;
        for &index in order {
            let Some(edges) = columns.get_mut(&index) else {
                previous = None;
                continue;
            };
            edges.left = previous.is_none();
            if let Some(neighbor) = previous.and_then(|id| columns.get_mut(&id)) {
                neighbor.right = false;
            }
            previous = Some(index);
        }
        Self {
            rows: range.first..=range.last,
            columns,
        }
    }

    fn cell(&self, row: usize, column: usize) -> Option<Edges<bool>> {
        if !self.rows.contains(&row) {
            return None;
        }
        Some(Edges {
            top: row == *self.rows.start(),
            bottom: row == *self.rows.end(),
            ..*self.columns.get(&column)?
        })
    }
}

/// Keep the range visible over dirty cells without moving the text inside.
fn selection_stroke(edges: Edges<bool>, active: bool) -> Div {
    div()
        .absolute()
        .inset_0()
        .when(active || edges.top, |stroke| stroke.border_t_1())
        .when(active || edges.bottom, |stroke| stroke.border_b_1())
        .when(active || edges.left, |stroke| stroke.border_l_1())
        .when(active || edges.right, |stroke| stroke.border_r_1())
        .border_color(Hsla::from(accent()).opacity(if active { 1. } else { 0.55 }))
}

impl GridRange {
    fn between(anchor: (usize, usize), end: (usize, usize), order: &[usize]) -> Self {
        let a = order.iter().position(|ix| *ix == anchor.1);
        let b = order.iter().position(|ix| *ix == end.1);
        let columns = match (a, b) {
            (Some(a), Some(b)) => order[a.min(b)..=a.max(b)].to_vec(),
            _ => vec![end.1],
        };
        Self {
            first: anchor.0.min(end.0),
            last: anchor.0.max(end.0),
            columns,
        }
    }
}

fn reveal_column(start: f32, width: f32, offset: f32, visible: f32) -> f32 {
    if start < offset || width >= visible {
        start
    } else {
        offset.max(start + width - visible)
    }
}

// Sampling bounds the work done on re-layout, including for large BLOBs and text fields.
// Reserve a little more space for wide glyphs, and preserve explicit widths on resize.
fn label_width(value: &str) -> f32 {
    value
        .chars()
        .take(44)
        .map(|ch| if ch.is_ascii() { 7.5 } else { 14. })
        .sum()
}

fn display_width(value: &DbValue) -> f32 {
    match value {
        DbValue::Text(text) | DbValue::Json(text) | DbValue::DateTime(text) => label_width(text),
        DbValue::Bytes(_) => 110.,
        _ => label_width(&value.display()),
    }
}

fn column_widths(
    result: &QueryResultSet,
    overrides: &BTreeMap<String, f32>,
    hidden: &BTreeSet<String>,
    viewport: f32,
) -> BTreeMap<String, f32> {
    let mut widths = BTreeMap::new();
    let mut natural_width = gutter(result.rows.len());
    let mut stretch = 0;
    for (index, col) in result.columns.iter().enumerate() {
        if hidden.contains(&col.name) {
            continue;
        }
        let width = overrides.get(&col.name).copied().unwrap_or_else(|| {
            stretch += 1;
            let data = result
                .rows
                .iter()
                .take(24)
                .filter_map(|row| row.get(index))
                .map(display_width)
                .fold(0f32, f32::max);
            (label_width(&col.name) + 47.)
                .max(data + 29.)
                .clamp(92., 310.)
                .ceil()
        });
        widths.insert(col.name.clone(), width);
        natural_width += width;
    }
    if stretch > 0 && viewport > natural_width {
        let extra = ((viewport - natural_width) / stretch as f32).min(140.);
        for (name, width) in &mut widths {
            if !overrides.contains_key(name) {
                *width += extra;
            }
        }
    }
    widths
}

/// Whether a text starts like 2026-12-25. Some databases have no type for dates.
fn starts_with_date(text: &str) -> bool {
    text.as_bytes().get(4) == Some(&b'-')
        && text.as_bytes().get(7) == Some(&b'-')
        && text
            .get(..4)
            .is_some_and(|year| year.parse::<u16>().is_ok())
}

/// Lets the pinned parts of a grid row light up together with it.
const ROW_GROUP: &str = "result-row";

fn is_number(family: Family) -> bool {
    matches!(family, Family::Integer | Family::Decimal)
}

/// Whether the first values of a column are decimals of one scale, such as `12.50`. The drivers
/// pass them on as text, because a float would change them.
fn holds_decimals(result: &QueryResultSet, index: usize) -> bool {
    let scale = |text: &str| {
        let (whole, fraction) = text.strip_prefix('-').unwrap_or(text).split_once('.')?;
        let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        (digits(whole) && digits(fraction)).then_some(fraction.len())
    };
    let mut scales = result
        .rows
        .iter()
        .take(24)
        .filter_map(|row| row.get(index))
        .filter(|value| !matches!(value, DbValue::Null))
        .map(|value| match value {
            DbValue::Text(text) => scale(text),
            _ => None,
        });
    let first = scales.next().flatten();
    first.is_some() && scales.all(|scale| scale == first)
}

/// Whether the cells of a column show numbers, going by its first values or else its type.
fn holds_numbers(result: &QueryResultSet, index: usize, declared: Option<Family>) -> bool {
    result
        .rows
        .iter()
        .take(24)
        .filter_map(|row| row.get(index))
        .find(|value| !matches!(value, DbValue::Null))
        .map(|value| Family::of(value, declared))
        .or(declared)
        .is_some_and(is_number)
}

pub(super) fn header_icon(result: &QueryResultSet, index: usize) -> I {
    let value = result
        .rows
        .iter()
        .take(24)
        .filter_map(|row| row.get(index))
        .find(|value| !matches!(value, DbValue::Null));
    match value {
        Some(DbValue::Int(_) | DbValue::Float(_)) => I::Hash,
        Some(DbValue::Bool(_)) => I::SquareCheck,
        Some(DbValue::Json(_)) => I::Braces,
        Some(DbValue::DateTime(_)) => I::CalendarDays,
        Some(DbValue::Bytes(_)) => I::Binary,
        // Nothing to tell the type from.
        None => I::Columns2,
        Some(DbValue::Text(text)) if starts_with_date(text) => I::CalendarDays,
        _ if holds_decimals(result, index) => I::Hash,
        _ => I::Type,
    }
}

pub(super) fn value_kind(value: &DbValue) -> &'static str {
    match value {
        DbValue::Null => "NULL",
        DbValue::Bool(_) => tr("布尔"),
        DbValue::Int(_) => tr("整数"),
        DbValue::Float(_) => tr("浮点数"),
        DbValue::Text(_) => tr("文本"),
        DbValue::Json(_) => "JSON",
        DbValue::Bytes(_) => tr("二进制"),
        DbValue::DateTime(_) => tr("日期时间"),
    }
}

/// Adds the commands that order the table by `column`, which now has this direction.
fn sort_items(
    menu: PopupMenu,
    owner: &Entity<Workspace>,
    column: &str,
    descending: Option<bool>,
) -> PopupMenu {
    let to = |down: bool| {
        let order = vec![(column.to_owned(), down)];
        move |s: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>| {
            s.order_grid(order.clone(), cx)
        }
    };
    menu.check_side(Side::Right)
        .item(item(owner, tr("升序排列"), I::ArrowUp, to(false)).checked(descending == Some(false)))
        .item(item(owner, tr("降序排列"), I::ArrowDown, to(true)).checked(descending == Some(true)))
        .when(descending.is_some(), |menu| {
            let column = column.to_owned();
            menu.item(item(owner, tr("取消排序"), I::X, move |s, _, cx| {
                let mut order = s.order_by.clone();
                order.retain(|(name, _)| *name != column);
                s.order_grid(order, cx)
            }))
        })
        .separator()
}

fn status_color(value: &str) -> Option<Rgba> {
    Some(match value.to_ascii_lowercase().as_str() {
        "已完成" | "已付款" | "已支付" | "completed" | "paid" | "active" | "success" => {
            good()
        }
        "已发货" | "运输中" | "shipped" | "processing" => info(),
        "待付款" | "待支付" | "pending" => warning(),
        "已取消" | "已退款" | "failed" | "refunded" | "cancelled" => danger(),
        _ => return None,
    })
}

pub(super) fn result_switch(
    id: impl Into<ElementId>,
    active: bool,
    icon: I,
    title: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let id: ElementId = id.into();
    let t = motion::progress_bool((id.clone(), "active"), active, window, cx);
    row()
        .id(id)
        .map(reachable)
        .role(Role::Tab)
        .aria_selected(active)
        .h_full()
        .flex_shrink_0()
        .gap(px(6.))
        .px(px(9.))
        .text_size(px(13.))
        .font_medium()
        .cursor_pointer()
        .border_b_2()
        .border_color(Hsla::from(accent()).opacity(t))
        .text_color(motion::mix_rgba(muted(), accent(), t))
        .hover(|s| s.text_color(ink()).bg(panel()))
        .child(glyph(icon, 15.))
        .child(title.into())
}

impl Workspace {
    pub(super) fn is_grid_tab(&self) -> bool {
        self.query_tabs
            .get(self.active_tab_index)
            .is_some_and(|tab| tab.grid_context.is_some())
    }

    pub(super) fn open_messages(&mut self, cx: &mut Context<Self>) {
        self.inspect_results();
        self.show_messages = true;
        if let Some(tab) = self.query_tabs.get_mut(self.active_tab_index) {
            tab.presentation.results_mode = ResultsMode::Expanded;
        }
        self.clear_cell_selection();
        cx.notify();
    }

    pub(super) fn result_tab(
        index: usize,
        label: String,
        count: u64,
        active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        result_switch(("result", index), active, I::Table2, label, window, cx)
            .child(
                div()
                    .rounded(px(4.))
                    .px(px(5.))
                    .bg(if active { selected() } else { panel() })
                    .text_size(px(11.))
                    .child(count.to_string()),
            )
            .on_click(cx.listener(move |s, _, _, cx| s.select_result(index, cx)))
    }

    pub(super) fn select_result(&mut self, index: usize, cx: &mut Context<Self>) {
        self.inspect_results();
        self.show_messages = false;
        if let Some(tab) = self.query_tabs.get_mut(self.active_tab_index) {
            tab.presentation.results_mode = ResultsMode::Expanded;
        }
        if self.selected_result != index {
            self.selected_result = index;
            if let Some(tab) = self.query_tabs.get_mut(self.active_tab_index) {
                tab.selected_result = index;
            }
            self.clear_grid_inspector_selection();
            self.hidden_columns.clear();
            self.grid_horizontal_scroll
                .set_offset(point(px(0.), px(0.)));
            self.grid_vertical_scroll
                .scroll_to_item(0, ScrollStrategy::Top);
            self.invalidate_plugin_rows();
        }
        cx.notify();
    }

    fn copy_selection(&self, format: &str, cx: &mut Context<Self>) {
        let Some((columns, rows)) = self.selected_rows_for_copy() else {
            *self.notice.lock() = tr("请先选择要复制的单元格").into();
            cx.notify();
            return;
        };
        let kind = self
            .session
            .active
            .as_ref()
            .map(|a| a.config.kind.clone())
            .unwrap_or_default();
        let copied = if format == "value" && rows.len() == 1 && rows[0].len() == 1 {
            Ok(rows[0][0].display())
        } else if format == "value" {
            Ok(rows
                .iter()
                .map(|r| r.iter().map(tsv_field).collect::<Vec<_>>().join("\t"))
                .collect::<Vec<_>>()
                .join("\n"))
        } else if self.grid_query {
            let name = self
                .selected_table
                .lock()
                .clone()
                .unwrap_or_else(|| "exported_data".into());
            let namespace = self
                .session
                .active
                .as_ref()
                .and_then(|a| a.config.schema.as_deref())
                .filter(|_| kind.spans_schemas());
            format_rows_copy_into_with_schema(
                format,
                &columns,
                &rows,
                &kind,
                &name,
                namespace,
                self.schema.lock().as_ref(),
            )
        } else {
            format_rows_copy(format, &columns, &rows, &kind)
        };
        *self.notice.lock() = match copied {
            Ok(text) => {
                cx.write_to_clipboard(text.into());
                tf!(
                    "已复制 {} 个单元格",
                    "Cells copied: {}",
                    rows.len() * columns.len()
                )
            }
            Err(error) => tf!("复制失败 · {error}", "Copy failed · {error}"),
        };
        cx.notify();
    }

    pub(super) fn toggle_column(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.editing_cell.is_some()
            && self
                .selected_cell
                .as_ref()
                .is_some_and(|p| p.columns[p.col] == name)
        {
            *self.notice.lock() = tr("请先完成当前单元格编辑").into();
            cx.notify();
            return;
        }
        if !self.hidden_columns.remove(name) {
            let can_hide = self
                .results
                .lock()
                .get(self.selected_result)
                .is_some_and(|r| {
                    for_display(r.clone())
                        .columns
                        .iter()
                        .any(|c| c.name != name && !self.hidden_columns.contains(&c.name))
                });
            if can_hide {
                self.hidden_columns.insert(name.to_owned());
                self.frozen_columns.remove(name);
                let index = self.results.lock().get(self.selected_result).and_then(|r| {
                    for_display(r.clone())
                        .columns
                        .iter()
                        .position(|col| col.name == name)
                });
                if let Some(ix) = index
                    && let Some(range) = &mut self.selected_grid_range
                {
                    range.columns.retain(|&i| i != ix);
                    if range.columns.is_empty() {
                        self.selected_grid_range = None;
                    }
                }
            } else {
                *self.notice.lock() = tr("请至少保留一列").into();
            }
        }
        cx.notify();
    }

    /// Steps the order of a column: ascending, descending, none.
    fn sort_grid(&mut self, column: &str, multiple: bool, cx: &mut Context<Self>) {
        let mut order = self.order_by.clone();
        let previous = order.iter().position(|(name, _)| name == column);
        if !multiple && (previous.is_none() || order.len() != 1) {
            order = vec![(column.to_owned(), false)];
        } else if let Some(i) = previous {
            if order[i].1 {
                order.remove(i);
            } else {
                order[i].1 = true;
            }
        } else {
            order.push((column.to_owned(), false));
        }
        self.order_grid(order, cx);
    }

    /// Loads the first page of the table in the order of these columns.
    fn order_grid(&mut self, order: Vec<(String, bool)>, cx: &mut Context<Self>) {
        if !self.grid_query
            || self.session.is_running
            || self.is_importing
            || self.session.export_cancel.is_some()
            || self.has_grid_drafts()
            || self.editing_cell.is_some()
        {
            *self.notice.lock() = tr("请先完成当前操作，再对数据排序").into();
            cx.notify();
            return;
        }
        self.order_by = order;
        self.page_offset = 0;
        self.apply_filter(cx);
    }

    fn result_header(
        &self,
        tab: &QueryTab,
        selected: &QueryResultSet,
        index: usize,
        (width, frozen, numeric): (f32, bool, bool),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let name = selected.columns[index].name.clone();
        let owner = cx.entity();
        let sort_name = name.clone();
        let resize_name = name.clone();
        let copy_name = tab
            .results
            .lock()
            .get(tab.selected_result)
            .and_then(|r| r.columns.get(index))
            .map(|col| col.name.clone())
            .unwrap_or_else(|| name.clone());
        let hide_name = name.clone();
        let pin_name = name.clone();
        let reset_name = name.clone();
        let focused = self.input.as_ref() == Some(&tab.state);
        let grid = focused && self.grid_query && self.grid_kind().row_filter().is_some();
        let icon = if frozen {
            I::Pin
        } else if grid {
            self.schema
                .lock()
                .as_ref()
                .and_then(|s| s.columns.iter().find(|c| c.name == name))
                .filter(|c| !c.data_type.trim().is_empty())
                .map(|c| structure::field_icon(&c.data_type))
                .unwrap_or_else(|| header_icon(selected, index))
        } else {
            header_icon(selected, index)
        };
        let sort = self
            .order_by
            .iter()
            .enumerate()
            .find(|(_, (field, _))| grid && field == &name);
        let direction = sort.map(|(_, (_, descending))| *descending);
        let range_column = focused
            && self
                .selected_grid_range
                .as_ref()
                .is_some_and(|range| range.columns.contains(&index));
        let active_column = range_column
            && self
                .selected_cell
                .as_ref()
                .is_some_and(|cell| cell.col == index);
        let order_name = name.clone();
        let resize = div()
            .id(("resize-column", index))
            .absolute()
            .top_0()
            .right_0()
            .w_2()
            .h_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_end()
            .child(div().w(px(1.)).h_4().bg(cx.theme().border))
            .cursor_col_resize()
            .hover(|s| s.bg(Hsla::from(accent()).opacity(0.25)))
            .on_drag(
                ColumnResizeDrag {
                    column: resize_name,
                    initial_width: width,
                    start_x: Arc::new(Mutex::new(None)),
                    local_offset_x: Arc::new(Mutex::new(None)),
                },
                |drag, offset, _, cx| {
                    *drag.local_offset_x.lock() = Some(f32::from(offset.x));
                    cx.new(|_| Empty)
                },
            )
            .on_drag_move(
                cx.listener(move |s, event: &DragMoveEvent<ColumnResizeDrag>, _, cx| {
                    let drag = event.drag(cx);
                    let start = *drag.start_x.lock().get_or_insert_with(|| {
                        f32::from(event.bounds.origin.x) + drag.local_offset_x.lock().unwrap_or(0.)
                    });
                    let width = (drag.initial_width + f32::from(event.event.position.x) - start)
                        .clamp(60., 1000.);
                    s.column_widths.insert(drag.column.clone(), width);
                    cx.notify();
                }),
            )
            .on_click(|_, _, cx| cx.stop_propagation());
        row()
            .id(("result-header", index))
            .relative()
            .h(px(HEADER))
            .w(px(width))
            .px(CELL_INSET)
            .gap_1()
            // Over the numbers, which end at the right of the column.
            .when(numeric, |header| header.justify_end())
            .flex_shrink_0()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().table_head)
            .when(range_column, |header| header.bg(cx.theme().table_active))
            .when(active_column, |header| {
                header.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .h(TAB_INDICATOR_HEIGHT)
                        .w_full()
                        .bg(cx.theme().table_active_border),
                )
            })
            .text_color(cx.theme().table_head_foreground)
            .text_xs()
            .child(glyph(icon, 13.).text_color(if frozen { accent() } else { soft_icon() }))
            // Not on the row, or the menu below would inherit it.
            .child(
                div()
                    .min_w_0()
                    .when(!numeric, |name| name.flex_1())
                    .truncate()
                    .font_semibold()
                    .child(name),
            )
            .when_some(sort, |h, (i, (_, desc))| {
                h.child(
                    glyph(if *desc { I::ArrowDown } else { I::ArrowUp }, 13.).text_color(accent()),
                )
                .when(self.order_by.len() > 1, |h| h.child((i + 1).to_string()))
            })
            .when(grid, |h| {
                h.hover(|s| s.bg(hover()))
                    .on_click(cx.listener(move |s, e: &ClickEvent, _, cx| {
                        s.sort_grid(&sort_name, e.modifiers().shift, cx)
                    }))
            })
            .child(resize)
            .context_menu(move |m, _, _| {
                let m = m.when(grid, |m| sort_items(m, &owner, &order_name, direction));
                let copy_name = copy_name.clone();
                let pin = pin_name.clone();
                let hide = hide_name.clone();
                let reset = reset_name.clone();
                m.item(item(
                    &owner,
                    tr("复制列名"),
                    I::Copy,
                    move |_, _, cx| cx.write_to_clipboard(copy_name.clone().into()),
                ))
                .item(item(
                    &owner,
                    if frozen {
                        tr("取消固定")
                    } else {
                        tr("固定到左侧")
                    },
                    if frozen { I::PinOff } else { I::Pin },
                    move |s, _, cx| {
                        if !s.frozen_columns.remove(&pin) {
                            s.frozen_columns.insert(pin.clone());
                        }
                        cx.notify();
                    },
                ))
                .item(item(
                    &owner,
                    by_locale(tr("隐藏列"), "Hide column"),
                    I::EyeOff,
                    move |s, _, cx| s.toggle_column(&hide, cx),
                ))
                .item(item(
                    &owner,
                    tr("自动调整列宽"),
                    I::ArrowLeftRight,
                    move |s, _, cx| {
                        s.column_widths.remove(&reset);
                        cx.notify();
                    },
                ))
            })
    }

    /// The table that the tab shows, if the loaded catalog of its database does not have it.
    fn missing_table(&self, tab: &QueryTab) -> Option<String> {
        let (source, table) = tab.object()?;
        let active = self.session.active.as_ref()?;
        if self.session.object_catalog_loading || !source.matches(&active.config) {
            return None;
        }
        let objects = self.session.objects.lock();
        (!objects.is_empty() && !objects.iter().any(|name| name == table)).then(|| table.to_owned())
    }

    /// Why a tab cannot show its table, if the table is gone, and the way out.
    pub(super) fn missing_table_note(
        &self,
        tab: &QueryTab,
        cx: &mut Context<Self>,
    ) -> Option<(String, Button)> {
        let table = self.missing_table(tab)?;
        let id = tab.state.entity_id();
        let reason = tf!(
            "对象目录里没有“{table}”，它可能已被改名或删除。",
            "“{table}” is not in the object catalog. It may have been renamed or dropped."
        );
        let close = tool("close-missing-table", I::X, tr("关闭标签")).on_click(cx.listener(
            move |s, _, w, cx| {
                if let Some(index) = s.tab_index(id) {
                    s.close_query_tab(index, w, cx);
                }
            },
        ));
        Some((reason, close))
    }

    fn result_message(
        &self,
        tab: &QueryTab,
        kind: Message,
        text: String,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let (icon, color, title) = kind.heading();
        let failed = matches!(kind, Message::Failed | Message::ReadFailed);
        let missing = (kind == Message::ReadFailed)
            .then(|| self.missing_table_note(tab, cx))
            .flatten();
        let fixable = kind == Message::Failed
            && self.offers_ai()
            && tab.ai.run.as_ref().is_some_and(|run| run.failure.is_some());
        let stuck = fixable && tab.ai.repairs.is_stuck();
        let filtered =
            kind == Message::ReadFailed && missing.is_none() && self.has_grid_filters(cx);
        let (reason, close) = missing.unzip();
        let compact = width < 320.;
        let stack = compact || stuck && width < 560.;
        let has_actions = filtered || close.is_some() || fixable;
        let actions = row()
            .flex_shrink_0()
            .gap_1()
            .when(filtered, |r| {
                r.child(
                    tool("clear-failed-filter", I::X, tr("清除筛选"))
                        .on_click(cx.listener(|s, _, w, cx| s.clear_grid_filters(w, cx))),
                )
            })
            .when_some(close, |r, close| r.child(close))
            .when(stuck, |r| {
                r.child(
                    compact_tool("ask-agent", I::Bot, tr("交给 Agent 查清原因"), compact)
                        .on_click(cx.listener(|s, _, w, cx| s.investigate_with_agent(w, cx))),
                )
            })
            .when(fixable, |r| {
                r.child(
                    tool("fix-with-ai", I::Sparkles, tr("用 AI 修复"))
                        .on_click(cx.listener(|s, _, w, cx| s.fix_with_ai(w, cx))),
                )
            });
        let (inline, below) = match (has_actions, stack) {
            (true, true) => (None, Some(actions)),
            (true, false) => (Some(actions), None),
            (false, _) => (None, None),
        };
        let heading = row()
            .gap_1()
            .text_color(color)
            .text_size(rems(0.8125))
            .child(glyph(icon, 16.))
            .child(div().min_w_0().flex_1().font_semibold().child(title))
            .children(inline)
            .when(!text.is_empty(), |r| {
                let copy = text.clone();
                r.child(
                    icon_btn("copy-message", I::Copy, tr("复制消息"))
                        .on_click(move |_, _, cx| cx.write_to_clipboard(copy.clone().into())),
                )
            });
        column().flex_1().overflow_hidden().child(
            column()
                .map(|body| {
                    if compact {
                        body.p_2().gap_1()
                    } else {
                        body.p_4().gap_2()
                    }
                })
                .overflow_y_scrollbar()
                .child(heading)
                .children(below)
                .when_some(reason, |body, reason| {
                    body.child(div().text_size(rems(0.8125)).child(reason))
                })
                .when(!text.is_empty(), |body| {
                    body.child(
                        div()
                            .text_size(rems(0.8125))
                            .when(failed, |text| text.font_family(mono_font()))
                            .text_color(subtext())
                            .child(text),
                    )
                }),
        )
    }

    fn toggle_results_button(tab: &QueryTab, collapsed: bool, cx: &Context<Self>) -> Button {
        let editor = tab.state.entity_id();
        let (icon, label) = if collapsed {
            (I::ChevronUp, tr("展开查询结果"))
        } else {
            (I::ChevronDown, tr("折叠查询结果"))
        };
        icon_btn("toggle-results", icon, label)
            .size(rems(1.5))
            .on_click(cx.listener(move |s, _, w, cx| {
                if let Some(index) = s.tab_index(editor)
                    && let Some(tab) = s.query_tabs.get_mut(index)
                {
                    tab.presentation.results_mode = if collapsed {
                        ResultsMode::Expanded
                    } else {
                        ResultsMode::Collapsed
                    };
                    w.focus(tab.state.read(cx).presentation().focus_handle(), cx);
                    cx.notify();
                }
            }))
    }

    pub(super) fn render_results(
        &self,
        collapsed: bool,
        tab: &QueryTab,
        viewport_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let grid = tab.grid_context.is_some();
        let focused = self.input.as_ref() == Some(&tab.state);
        let running = self.session.running_editor == Some(tab.state.entity_id());
        if !grid
            && !collapsed
            && let Some(view) = tab.presentation.comparison.as_ref()
        {
            return column().size_full().overflow_hidden().child(view.clone());
        }
        if !grid && let Some(detail) = self.render_plan(tab, viewport_width, window, cx) {
            return detail;
        }
        let output = tab.output.lock().clone();
        let results = tab.results.lock();
        let selected_index = tab.selected_result.min(results.len().saturating_sub(1));
        let current = results.get(selected_index).cloned().map(for_display);
        let live = results.len().saturating_sub(tab.presentation.pins.len());
        let pinned = selected_index >= live && current.is_some();
        let empty = live == 0;
        let batch = tab.presentation.batch.as_ref().filter(|_| live > 1);
        let message = !grid
            && (!pinned && batch.is_some_and(|b| b.first_table().is_none())
                || if focused {
                    self.show_messages
                } else {
                    tab.presentation.messages
                });
        let mut top = tab_strip_row().pl_2().pr_1().gap_0p5();
        if !grid {
            let strip = if let Some(batch) = batch {
                batch.switches(selected_index, message, viewport_width - 85., window, cx)
            } else {
                let icons_only = viewport_width < 320.;
                let show_result_tab = !empty || !pinned;
                let has_live_result = results
                    .first()
                    .filter(|r| live > 0 && !r.columns.is_empty())
                    .map(|r| r.rows.len());
                let msg_ix = usize::from(show_result_tab);
                let active_ix = if message { msg_ix } else { 0 };
                let tab_bar = tab_strip(("sql-result-tabs", tab.state.entity_id()))
                    .bg(paper())
                    .when(!pinned || message, |bar| bar.selected_index(active_ix))
                    .on_click(cx.listener(move |s, ix: &usize, _, cx| {
                        if show_result_tab && *ix == 0 {
                            s.select_result(0, cx);
                        } else {
                            s.open_messages(cx);
                        }
                    }))
                    .when(show_result_tab, |bar| {
                        let result_tab = result_tab_label(
                            ("result-data-tab", tab.state.entity_id()),
                            I::Table2,
                            tr("结果"),
                            icons_only,
                        )
                        .when_some(
                            has_live_result.filter(|_| !icons_only),
                            |t, count| {
                                t.suffix(
                                    row()
                                        .ml_0p5()
                                        .h_4()
                                        .min_w_5()
                                        .justify_center()
                                        .rounded_sm()
                                        .px_1p5()
                                        .bg(if !message && !pinned {
                                            selected()
                                        } else {
                                            panel()
                                        })
                                        .text_color(if !message && !pinned {
                                            accent()
                                        } else {
                                            muted()
                                        })
                                        .text_size(rems(0.6875))
                                        .font_medium()
                                        .child(count_text(count)),
                                )
                            },
                        );
                        bar.child(result_tab)
                    })
                    .child(result_tab_label(
                        ("result-message-tab", tab.state.entity_id()),
                        I::SquareTerminal,
                        tr("消息"),
                        icons_only,
                    ));
                row().h_full().flex_1().overflow_hidden().child(tab_bar)
            };
            top = top.child(strip);
            // Several results and the list of pinned ones leave less room. The tab names go first;
            // the execution log shows the time too.
            let crowded = batch.is_some() && !message && !tab.presentation.pins.is_empty();
            if !empty
                && (!message || batch.is_some())
                && !running
                && !pinned
                && viewport_width > if crowded { 732. } else { 642. }
                && let Some((_, time)) = output.rsplit_once(" · ")
                && time.ends_with(" ms")
            {
                top = top.child(
                    row()
                        .gap_1()
                        .mr_2()
                        .text_size(px(12.))
                        .text_color(muted())
                        .child(glyph(I::Clock, 13.))
                        .child(time.to_owned()),
                );
            }
        }
        drop(results);
        let mut body = column().size_full().bg(paper()).overflow_hidden();
        if !grid {
            if collapsed {
                return body.child(top.child(Self::toggle_results_button(tab, collapsed, cx)));
            }
            if !tab.presentation.pins.is_empty()
                || viewport_width >= COMPACT_RESULT_WIDTH
                    && !message
                    && current.as_ref().is_some_and(|r| !r.columns.is_empty())
            {
                top = top.child(self.pin_menu(tab, live, message, viewport_width < 570., cx));
            }
            if current.as_ref().is_some_and(|r| !r.columns.is_empty()) && !message {
                top = top.child(self.result_tools(tab, viewport_width, cx));
            }
            body = body.child(top.child(Self::toggle_results_button(tab, collapsed, cx)));
        }
        let tab_mode_id = ElementId::NamedChild(
            ElementId::from(("result-mode", tab.state.entity_id())).into(),
            if message { "msg" } else { "grid" }.into(),
        );
        if message {
            let content = if let Some(batch) = batch {
                batch.render(cx)
            } else {
                let cancelled = output == tr("已取消查询");
                let kind = if cancelled {
                    Message::Cancelled
                } else if empty && !output.is_empty() {
                    Message::Failed
                } else if empty {
                    Message::Pending
                } else {
                    Message::Completed
                };
                self.result_message(
                    tab,
                    kind,
                    if output.is_empty() {
                        tr("尚未执行查询").into()
                    } else if cancelled {
                        String::new()
                    } else {
                        output
                    },
                    viewport_width,
                    cx,
                )
            };
            return body.child(
                column()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(motion::enter_surface(tab_mode_id, content, window, cx)),
            );
        }
        let Some(result) = current else {
            if grid && !output.is_empty() {
                return body.child(self.result_message(
                    tab,
                    Message::ReadFailed,
                    output,
                    viewport_width,
                    cx,
                ));
            }
            let loading = grid || running;
            let (icon, title, description) = if loading {
                (I::Loader, tr("正在读取数据…"), String::new())
            } else if self.session.active.is_none() {
                (
                    I::Unplug,
                    tr("尚未连接数据库"),
                    tr("选择左侧连接，或打开示例商店").into(),
                )
            } else {
                (
                    I::Table2,
                    tr("暂无查询结果"),
                    tf!(
                        "按 {} 运行当前语句或选区",
                        "Press {} to run the current statement or selection",
                        self.shortcut_hint("execute_query", cx)
                    ),
                )
            };
            return body.child(
                column()
                    .flex_1()
                    .justify_center()
                    .items_center()
                    .gap_2()
                    .map(|col| {
                        if loading {
                            col.child(motion::spinner(24., accent()))
                        } else {
                            col.child(glyph(icon, 24.).text_color(soft_icon()))
                        }
                    })
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .text_color(subtext())
                            .child(title),
                    )
                    .when(!description.is_empty(), |c| {
                        c.child(div().text_xs().text_color(muted()).child(description))
                    }),
            );
        };
        if result.columns.is_empty() {
            return body.child(self.result_message(
                tab,
                Message::AffectedRows,
                tf!(
                    "影响了 {} 行",
                    "Rows affected: {}",
                    count_text(result.affected_rows)
                ),
                viewport_width,
                cx,
            ));
        }
        let grid_el = self.result_grid(tab, &result, selected_index, viewport_width, cx);
        if grid {
            body.child(grid_el)
        } else {
            body.child(
                column()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(motion::enter_surface(tab_mode_id, grid_el, window, cx)),
            )
        }
    }

    /// The declared type of every result column that the open table has.
    fn declared_families(&self, result: &QueryResultSet) -> Vec<Option<Family>> {
        let schema = self.schema.lock();
        let Some(schema) = schema.as_ref() else {
            return Vec::new();
        };
        let mapping = schema
            .columns
            .iter()
            .filter_map(|field| {
                Family::declared(&field.data_type).map(|family| (field.name.as_str(), family))
            })
            .collect::<HashMap<_, _>>();
        result
            .columns
            .iter()
            .map(|column| mapping.get(column.name.as_str()).copied())
            .collect()
    }

    fn result_grid(
        &self,
        tab: &QueryTab,
        result: &QueryResultSet,
        selected_index: usize,
        viewport_width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let entity = cx.entity();
        let view = &tab.presentation;
        let focused = self.input.as_ref() == Some(&tab.state);
        let grid_focus_handle = view.focus.clone();
        let (overrides, hidden, pins) = if focused {
            (
                &self.column_widths,
                &self.hidden_columns,
                &self.frozen_columns,
            )
        } else {
            (&view.widths, &view.hidden, &view.frozen)
        };
        let widths = column_widths(result, overrides, hidden, viewport_width);
        let h_offset = -f32::from(view.horizontal.offset().x);
        let (visible, leading, trailing) = visible_grid_columns(
            &result.columns,
            hidden,
            &widths,
            pins,
            h_offset,
            viewport_width,
        );
        let gutter = gutter(result.rows.len());
        let grid_content_width = gutter
            + result
                .columns
                .iter()
                .filter_map(|c| widths.get(&c.name))
                .sum::<f32>();
        let cell_formatters = self.plugin_formatters.lock().clone();
        let grid_query = tab.grid_context.is_some()
            && (focused && self.grid_query
                || !focused
                    && self.selected_table.lock().as_deref()
                        == tab.grid_context.as_ref().map(|g| g.table.as_str()));
        let declared = if grid_query {
            self.declared_families(result)
        } else {
            (0..result.columns.len())
                .map(|index| holds_decimals(result, index).then_some(Family::Decimal))
                .collect()
        };
        let mut scrolling = Vec::new();
        let mut frozen_headers = Vec::new();
        let mut frozen_width = gutter;
        let mut rendered_columns = Vec::new();
        for (index, col) in result.columns.iter().enumerate() {
            let Some(&width) = widths.get(&col.name) else {
                continue;
            };
            let frozen = pins.contains(&col.name);
            if !frozen && !visible.contains(&index) {
                continue;
            }
            let numeric = holds_numbers(result, index, declared.get(index).copied().flatten());
            let header = self.result_header(tab, result, index, (width, frozen, numeric), cx);
            if frozen {
                let left = px(frozen_width);
                let header = div().absolute().left(left).top_0().child(header);
                frozen_headers.push(pinned(&view.horizontal, left, header));
                frozen_width += width;
            } else {
                scrolling.push(header);
            }
            let formatter = cell_formatters
                .iter()
                .rposition(|f| f.column.as_deref().is_none_or(|name| name == col.name));
            let status = matches!(
                col.name.to_ascii_lowercase().as_str(),
                "status" | "state" | "状态"
            );
            rendered_columns.push((index, frozen, width, formatter, status, numeric));
        }
        let headers = row()
            .relative()
            .h(px(HEADER))
            .w(px(grid_content_width))
            .flex_shrink_0()
            .child(div().w(px(frozen_width + leading)).flex_shrink_0())
            .children(scrolling)
            .child(div().w(px(trailing)).flex_shrink_0())
            .children(frozen_headers)
            .child(pinned(
                &view.horizontal,
                px(0.),
                row()
                    .absolute()
                    .top_0()
                    .left_0()
                    .h(px(HEADER))
                    .w(px(gutter))
                    .justify_center()
                    .bg(panel())
                    .border_r_1()
                    .border_b_1()
                    .border_color(line())
                    .text_color(soft_icon())
                    .text_xs()
                    .child("#"),
            ));
        let read_only = self.grid_is_read_only();
        let row_data = result.rows.clone();
        let database_row_count = row_data.len();
        let staged_row_inserts = if grid_query {
            self.staged_row_inserts.clone()
        } else {
            vec![]
        };
        let count = database_row_count + staged_row_inserts.len();
        let filtered = self.has_grid_filters(cx);
        let colors = self.settings_snapshot.cell_colors;
        let mut hints = HashMap::new();
        if !staged_row_inserts.is_empty()
            && let Some(active) = &self.session.active
            && let Some(schema) = self.schema.lock().as_ref()
        {
            for (i, name) in result.columns.iter().enumerate() {
                if let Some(field) = schema.columns.iter().find(|c| c.name == name.name) {
                    if field.default_value.is_some()
                        || edits::automatic_value(&active.config.kind, schema, field)
                    {
                        hints.insert(i, "DEFAULT");
                    } else if !field.nullable {
                        hints.insert(i, tr("必填"));
                    }
                }
            }
        }
        let staged_row_edits = if grid_query {
            self.staged_row_edits.clone()
        } else {
            Default::default()
        };
        let staged_row_deletions = self
            .staged_row_deletions
            .keys()
            .filter(|_| grid_query)
            .copied()
            .collect::<BTreeSet<_>>();
        let row_offset = tab.grid_context.as_ref().map_or(0, |g| {
            if focused {
                self.page_offset
            } else {
                g.session.page_offset
            }
        }) as usize;
        let selected_columns = Arc::new(
            result
                .columns
                .iter()
                .map(|column| column.name.clone())
                .collect::<Vec<_>>(),
        );
        let order = Arc::new(column_order(&result.columns, hidden, pins));
        let outline = self
            .selected_grid_range
            .as_ref()
            .filter(|_| focused)
            .map(|range| SelectionOutline::new(range, &order));
        let active_cell = if focused {
            self.selected_cell.as_ref().map(|p| (p.row, p.col))
        } else {
            None
        };
        let editing_cell = if focused { self.editing_cell } else { None };
        let grid_edit_input = self.fields.grid_edit.clone();
        let edit_rejected = self.cell_error.is_some();
        let scroll_area = view.horizontal.clone();
        let grid_row_height = self.grid_row_height;
        let tab_id = tab.state.entity_id();
        let row_entity = entity.clone();
        let row_focus_handle = grid_focus_handle.clone();
        let mut rows = uniform_list("result-row-list", count, move |visible_range, _, _| {
            visible_range
                .map(|row_index| {
                    let (
                        absolute_row,
                        row_selection,
                        row_is_deleted,
                        row_is_inserted,
                        changed_columns,
                    ) = if row_index < database_row_count {
                        let key = row_offset.saturating_add(row_index);
                        let staged = staged_row_edits.get(&key);
                        let changed_columns = staged
                            .map(|staged| {
                                staged
                                    .original
                                    .values()
                                    .iter()
                                    .zip(staged.updated.iter())
                                    .enumerate()
                                    .filter_map(|(index, (original, updated))| {
                                        (original != updated).then_some(index)
                                    })
                                    .collect::<std::collections::HashSet<_>>()
                            })
                            .unwrap_or_default();
                        (
                            key,
                            staged.map_or_else(
                                || GridRowSelection::Query {
                                    rows: row_data.clone(),
                                    index: row_index,
                                },
                                |staged| GridRowSelection::Owned(staged.updated.clone()),
                            ),
                            staged_row_deletions.contains(&key),
                            false,
                            changed_columns,
                        )
                    } else {
                        let insert_index = row_index - database_row_count;
                        (
                            row_offset + row_index,
                            GridRowSelection::Owned(
                                staged_row_inserts[insert_index].values.clone(),
                            ),
                            false,
                            true,
                            std::collections::HashSet::new(),
                        )
                    };
                    let base = if row_index % 2 == 0 {
                        paper()
                    } else {
                        stripe()
                    };
                    let mut scrollable_cells = Vec::new();
                    let mut frozen_cells = Vec::new();
                    let row_values = row_selection.values();
                    for (col_index, is_frozen, column_width, formatter, status, among_numbers) in
                        rendered_columns.iter().copied()
                    {
                        let Some(value) = row_values.get(col_index) else {
                            continue;
                        };
                        let hint = if row_is_inserted
                            && !staged_row_inserts[row_index - database_row_count].explicit_values
                                [col_index]
                        {
                            hints.get(&col_index).copied()
                        } else {
                            None
                        };
                        let label = hint.map(str::to_owned).unwrap_or_else(|| {
                            formatter
                                .and_then(|index| cell_formatters.get(index))
                                .map(|formatter| {
                                    crate::plugin_api::format_grid_cell_with_formatter(
                                        value, formatter,
                                    )
                                })
                                .unwrap_or_else(|| grid_cell_label(value))
                        });
                        let is_editing = editing_cell == Some((absolute_row, col_index));
                        let edges = outline
                            .as_ref()
                            .and_then(|range| range.cell(absolute_row, col_index));
                        let chosen = edges.is_some();
                        let active = active_cell == Some((absolute_row, col_index));
                        let cell_color = if row_is_deleted {
                            Some(faint_danger())
                        } else if changed_columns.contains(&col_index) {
                            Some(modified_cell())
                        } else if row_is_inserted {
                            Some(inserted_cell())
                        } else if chosen {
                            Some(selected())
                        } else {
                            None
                        };
                        let family = Family::of(value, declared.get(col_index).copied().flatten());
                        let numeric = is_number(family);
                        let tag_color = if status { status_color(&label) } else { None };
                        let color = if hint == Some(tr("必填")) {
                            warning()
                        } else {
                            family.color(colors, tag_color)
                        };
                        let cell_focus = row_focus_handle.clone();
                        let selection = GridPick {
                            order: order.clone(),
                            columns: selected_columns.clone(),
                            values: row_selection.clone(),
                            row: absolute_row,
                            col: col_index,
                        };
                        let right_selection = selection.clone();
                        let drag_selection = selection.clone();
                        let drag_owner = row_entity.clone();
                        let owner = row_entity.clone();
                        let context_owner = owner.clone();
                        let allow_edit = grid_query && !read_only && !row_is_deleted;
                        let cell = row()
                            .id(format!("cell-{selected_index}-{absolute_row}-{col_index}"))
                            .test_support()
                            .w(px(column_width))
                            .h(px(grid_row_height as f32))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .when(!chosen, |cell| cell.border_b_1().border_color(hairline()))
                            .when(is_frozen, |c| {
                                c.bg(base)
                                    .border_color(line())
                                    .border_r_1()
                                    // It covers the row, and with it the row's own hover.
                                    .when(cell_color.is_none(), |c| {
                                        c.group_hover(ROW_GROUP, |c| c.bg(hover()))
                                    })
                            })
                            .when_some(cell_color, |c, bg| c.bg(bg))
                            .when_some(
                                edges.filter(|e| {
                                    !is_editing
                                        && (active || e.top || e.bottom || e.left || e.right)
                                }),
                                |c, edges| c.relative().child(selection_stroke(edges, active)),
                            )
                            .when(row_is_deleted, |c| {
                                c.line_through().text_decoration_color(danger())
                            })
                            .when(!is_editing, |c| c.px(CELL_INSET))
                            .text_size(rems(0.8125))
                            .text_color(color)
                            .whitespace_nowrap()
                            // A missing number stands where the number would.
                            .when(
                                numeric || among_numbers && matches!(value, DbValue::Null),
                                |c| c.justify_end(),
                            )
                            .when(!is_editing, |c| {
                                c.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .when(
                                            numeric || matches!(value, DbValue::DateTime(_)),
                                            |t| t.font_family(mono_font()).text_size(px(12.5)),
                                        )
                                        .when(matches!(value, DbValue::Null), |t| {
                                            t.italic().text_size(px(12.))
                                        })
                                        .child(label),
                                )
                                .on_mouse_down(MouseButton::Right, move |_, _, app| {
                                    if !chosen {
                                        context_owner.update(app, |s, cx| {
                                            if s.editing_cell.is_none()
                                                && s.input
                                                    .as_ref()
                                                    .is_some_and(|i| i.entity_id() == tab_id)
                                            {
                                                s.pick_cell(&right_selection, false, cx);
                                            }
                                        });
                                    }
                                })
                                .on_mouse_down(MouseButton::Left, move |event, window, app| {
                                    owner.update(app, |s, cx| {
                                        if s.has_overlay()
                                            || s.input
                                                .as_ref()
                                                .is_none_or(|i| i.entity_id() != tab_id)
                                        {
                                            return;
                                        }
                                        if s.editing_cell.is_some() {
                                            s.stage_grid_cell_edit(cx);
                                            if s.editing_cell.is_some() {
                                                return;
                                            }
                                        }
                                        s.pick_cell(&selection, event.modifiers.shift, cx);
                                        if event.click_count >= 2 {
                                            // The grid takes focus on mouse down by default,
                                            // which would leave the new editor without it.
                                            window.prevent_default();
                                            if allow_edit {
                                                s.begin_cell_edit(
                                                    absolute_row,
                                                    col_index,
                                                    window,
                                                    cx,
                                                );
                                            } else if !s.is_open(DockPlacement::Right, cx) {
                                                s.toggle_panel(DockPlacement::Right, window, cx);
                                            }
                                        } else {
                                            s.grid_drag = Some(tab_id);
                                            window.focus(&cell_focus, cx);
                                        }
                                    });
                                })
                                .on_mouse_move(
                                    move |event, _, app| {
                                        if event.pressed_button != Some(MouseButton::Left) {
                                            return;
                                        }
                                        let current = drag_owner.read(app);
                                        if current.grid_drag == Some(tab_id)
                                            && !current.has_overlay()
                                            && current.selected_cell.as_ref().is_none_or(|p| {
                                                (p.row, p.col) != (absolute_row, col_index)
                                            })
                                        {
                                            drag_owner.update(app, |s, cx| {
                                                s.pick_cell(&drag_selection, true, cx)
                                            });
                                        }
                                    },
                                )
                            })
                            .when(is_editing, |c| {
                                c.bg(paper()).child(
                                    Input::new(&grid_edit_input)
                                        .small()
                                        .appearance(false)
                                        .h_full()
                                        .px(CELL_INSET)
                                        .border_1()
                                        .border_color(if edit_rejected {
                                            danger()
                                        } else {
                                            accent()
                                        })
                                        .when(numeric || among_numbers, |input| {
                                            input
                                                .font_family(mono_font())
                                                .text_align(TextAlign::Right)
                                        })
                                        .aria_label(tr("编辑单元格")),
                                )
                            });
                        if is_frozen {
                            frozen_cells.push((column_width, cell));
                        } else {
                            scrollable_cells.push(cell);
                        }
                    }
                    let mut row = row()
                        .h(px(grid_row_height as f32))
                        .w(px(grid_content_width))
                        .relative()
                        .bg(base)
                        .group(ROW_GROUP)
                        .hover(|s| s.bg(hover()))
                        .child(div().w(px(frozen_width + leading)).flex_shrink_0())
                        .children(scrollable_cells)
                        .child(div().w(px(trailing)).flex_shrink_0());
                    let mut left = gutter;
                    for (width, cell) in frozen_cells {
                        let cell = cell.absolute().top_0().left(px(left));
                        row = row.child(pinned(&scroll_area, px(left), cell));
                        left += width;
                    }
                    let row_active = active_cell.is_some_and(|(row, _)| row == absolute_row);
                    let row_in_range = outline
                        .as_ref()
                        .is_some_and(|range| range.rows.contains(&absolute_row));
                    let selection = GridPick {
                        order: order.clone(),
                        columns: selected_columns.clone(),
                        values: row_selection.clone(),
                        row: absolute_row,
                        col: order.first().copied().unwrap_or(0),
                    };
                    let focus = row_focus_handle.clone();
                    let owner = row_entity.clone();
                    row.child(pinned(
                        &scroll_area,
                        px(0.),
                        div()
                            .id(("row-number", row_index))
                            .test_support()
                            .absolute()
                            .top_0()
                            .left_0()
                            .h(px(grid_row_height as f32))
                            .w(px(gutter))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.))
                            .font_family(mono_font())
                            .bg(if row_active {
                                selected()
                            } else if row_in_range {
                                hover()
                            } else {
                                panel()
                            })
                            .text_color(if row_active { accent() } else { muted() })
                            .when(row_active, |number| number.font_semibold())
                            .when(!row_active, |number| {
                                number.group_hover(ROW_GROUP, |number| number.bg(hover()))
                            })
                            .border_b_1()
                            .border_r_1()
                            .border_color(line())
                            .child(if row_is_inserted {
                                "+".to_owned()
                            } else {
                                (absolute_row + 1).to_string()
                            })
                            .on_click(move |_, w, cx| {
                                owner.update(cx, |s, cx| {
                                    if s.editing_cell.is_some() {
                                        return;
                                    }
                                    s.pick_cell(&selection, false, cx);
                                    s.selected_grid_range = Some(GridRange {
                                        first: absolute_row,
                                        last: absolute_row,
                                        columns: selection.order.as_ref().clone(),
                                    });
                                    w.focus(&focus, cx);
                                })
                            }),
                    ))
                })
                .collect()
        })
        .flex_grow_1()
        .w(px(grid_content_width))
        .min_h_0()
        .with_sizing_behavior(ListSizingBehavior::Infer)
        .track_scroll(&view.vertical);
        // Without this, each of the two scroll areas also follows the other direction of the wheel.
        rows.style().restrict_scroll_to_axis = Some(true);
        let scroll = column()
            .id("result-grid-scroll")
            .size_full()
            .track_focus(&grid_focus_handle)
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .track_scroll(&view.horizontal)
            .on_scroll(cx.listener(|_, event: &ScrollEvent, _, cx| {
                if f32::from(event.delta.pixel_delta(px(1.)).x).abs() > f32::EPSILON {
                    cx.notify();
                }
            }))
            .key_context(if editing_cell.is_some() {
                "TabulaCellInput"
            } else {
                "TabulaResultGrid"
            })
            .on_action(cx.listener(|s, _: &EditNextCell, w, cx| s.move_grid_edit(false, w, cx)))
            .on_action(cx.listener(|s, _: &EditPreviousCell, w, cx| s.move_grid_edit(true, w, cx)))
            .on_action(cx.listener(|s, _: &CancelGridEdit, w, cx| {
                s.cancel_grid_cell_edit(cx);
                if let Some(tab) = s.query_tabs.get(s.active_tab_index) {
                    w.focus(&tab.presentation.focus, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|s, _, _, _| s.grid_drag = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |s, _, _, _| {
                    if s.grid_drag == Some(tab_id) {
                        s.grid_drag = None;
                    }
                }),
            )
            .when(editing_cell.is_none(), |grid| {
                grid.on_action(
                    cx.listener(|s, _: &input_action::SelectAll, _, cx| s.select_grid_all(cx)),
                )
                .on_action(
                    cx.listener(|s, _: &input_action::Copy, _, cx| s.copy_selection("value", cx)),
                )
                .on_action(cx.listener(|s, _: &FindInGrid, w, cx| s.show_records(true, w, cx)))
                .when(grid_query && !read_only, |g| {
                    g.on_action(
                        cx.listener(|s, _: &input_action::Paste, w, cx| s.paste_grid(w, cx)),
                    )
                    .on_action(cx.listener(|s, _: &input_action::Undo, w, cx| {
                        s.step_grid_history(false, w, cx)
                    }))
                    .on_action(cx.listener(
                        |s, _: &input_action::Redo, w, cx| s.step_grid_history(true, w, cx),
                    ))
                })
            })
            .on_key_down(cx.listener(Self::result_key))
            .child(headers)
            .when(count > 0, |c| {
                c.child(
                    row()
                        .items_start()
                        .id("result-grid-body")
                        .flex_1()
                        .w(px(grid_content_width))
                        .min_h_0()
                        .child(rows),
                )
            })
            .when(count == 0, |c| {
                c.child(
                    row()
                        .px_4()
                        .h(px(55.))
                        .gap_2()
                        .text_sm()
                        .text_color(muted())
                        .child(glyph(I::Table2, 16.))
                        .child(if tab.grid_context.is_none() {
                            tr("查询返回了 0 行")
                        } else if !filtered && self.page_offset == 0 {
                            tr("此表暂无数据")
                        } else {
                            tr("没有符合条件的记录")
                        })
                        .when(tab.grid_context.is_some() && filtered, |r| {
                            r.child(
                                tool("show-all-rows", I::X, tr("清除筛选"))
                                    .text_color(accent())
                                    .on_click(
                                        cx.listener(|s, _, w, cx| s.clear_grid_filters(w, cx)),
                                    ),
                            )
                        }),
                )
            })
            .context_menu(move |m, window, cx| {
                let m = tall_menu(m, 0., window);
                let fk_jump = entity.read(cx).selected_cell.as_ref().and_then(|pick| {
                    let s = entity.read(cx);
                    if !s.grid_query {
                        return None;
                    }
                    let schema_guard = s.schema.lock();
                    let schema = schema_guard.as_ref()?;
                    let result = s.results.lock().get(s.selected_result)?.clone();
                    let kind = s.session.active.as_ref()?.config.kind.clone();
                    table_query::foreign_key_jump_target(
                        schema,
                        &result.columns,
                        pick.values.values(),
                        pick.col,
                        &kind,
                    )
                });
                let m = Self::copy_menu(m, &entity);
                m.separator()
                    .when(grid_query && entity.read(cx).grid_kind().is_sql(), |m| {
                        m.item(item(
                            &entity,
                            tr("按此值筛选"),
                            I::Funnel,
                            |s, _, cx| s.filter_by_selected_cell(false, cx),
                        ))
                        .item(item(&entity, tr("排除此值"), I::X, |s, _, cx| {
                            s.filter_by_selected_cell(true, cx)
                        }))
                        .when_some(fk_jump, |m, (target_table, target_schema, clause)| {
                            let label = tf!(
                                "跳转到关联表 · {target_table}",
                                "Go to related table · {target_table}"
                            );
                            m.item(item(&entity, label, I::Link2, move |s, w, cx| {
                                s.jump_to_foreign_key(
                                    target_table.clone(),
                                    target_schema.clone(),
                                    clause.clone(),
                                    w,
                                    cx,
                                )
                            }))
                        })
                        .separator()
                    })
                    .item(item(
                        &entity,
                        tr("展开单元格"),
                        I::Maximize2,
                        |s, w, cx| s.show_cell_detail(0, w, cx),
                    ))
                    .item(item(
                        &entity,
                        tr("在检查器中查看"),
                        I::PanelRightOpen,
                        |s, w, cx| {
                            if !s.is_open(DockPlacement::Right, cx) {
                                s.toggle_panel(DockPlacement::Right, w, cx);
                            }
                        },
                    ))
                    .item(item(
                        &entity,
                        tr("记录表单"),
                        I::PanelTopOpen,
                        |s, w, cx| s.show_records(false, w, cx),
                    ))
                    .item(item(
                        &entity,
                        tr("查找与替换"),
                        I::Replace,
                        |s, w, cx| s.show_records(true, w, cx),
                    ))
                    .when(grid_query && !read_only, |m| {
                        m.separator()
                            .item(item(
                                &entity,
                                tr("粘贴到选区"),
                                I::ClipboardPaste,
                                |s, w, cx| s.paste_grid(w, cx),
                            ))
                            .item(item(
                                &entity,
                                tr("复制为新行"),
                                I::CopyPlus,
                                |s, w, cx| s.duplicate_grid_row(w, cx),
                            ))
                            .item(
                                item(&entity, tr("标记删除行"), I::Trash, |s, _, cx| {
                                    s.stage_grid_row_delete(cx)
                                })
                                .danger(),
                            )
                    })
            });
        let handle = view.horizontal.clone();
        let owner = cx.weak_entity();
        column()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(scroll)
            .horizontal_scrollbar(&view.horizontal)
            .when(count > 0, |c| {
                c.child(
                    div()
                        .absolute()
                        .top(px(HEADER))
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .vertical_scrollbar(&view.vertical),
                )
            })
            .on_children_prepainted(move |_, window, cx| {
                // Dragging the scrollbar thumb and programmatic scrolling do
                // not dispatch a wheel event. Update the visible columns as well.
                if (-f32::from(handle.offset().x) - h_offset).abs() > 0.1 {
                    let owner = owner.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = owner.update(cx, |_, cx| cx.notify());
                    });
                }
            })
    }

    pub(super) fn take_grid_selection(&mut self) -> Option<SavedSelection> {
        let range = self.selected_grid_range.take()?;
        let results = self.results.lock();
        let result = results.get(self.selected_result)?;
        Some(SavedSelection {
            rows: Arc::downgrade(&result.rows),
            result: self.selected_result,
            page: self.grid_query.then_some(self.page_offset),
            range,
            anchor: self.selected_grid_anchor,
            cursor: self.selected_cell.as_ref().map(|cell| (cell.row, cell.col)),
        })
    }

    /// Restore only after this tab's page, columns and draft context are active.
    /// Do not scroll, change the inspector mode or start a new selection gesture.
    pub(super) fn restore_grid_selection(&mut self) {
        let Some(saved) = self
            .query_tabs
            .get_mut(self.active_tab_index)
            .and_then(|tab| tab.presentation.selection.take())
        else {
            return;
        };
        if self.show_messages
            || saved.result != self.selected_result
            || saved.page != self.grid_query.then_some(self.page_offset)
        {
            return;
        }
        let Some(result) = self
            .results
            .lock()
            .get(saved.result)
            .filter(|set| {
                saved
                    .rows
                    .upgrade()
                    .is_some_and(|rows| Arc::ptr_eq(&rows, &set.rows))
            })
            .cloned()
            .map(for_display)
        else {
            return;
        };
        let order = column_order(&result.columns, &self.hidden_columns, &self.frozen_columns);
        if self.row_selection(&result, saved.range.last).is_none()
            || saved.range.columns.iter().any(|&i| {
                result
                    .columns
                    .get(i)
                    .is_none_or(|col| self.hidden_columns.contains(&col.name))
            })
        {
            return;
        }
        if let Some(position) = saved.cursor {
            let Some(cell) = self.cell_at(&result, order, position) else {
                return;
            };
            self.selected_cell = Some(cell);
            self.selection_revision = self.selection_revision.wrapping_add(1);
        }
        self.selected_grid_anchor = saved.anchor;
        self.selected_grid_range = Some(saved.range);
    }

    fn row_selection(&self, set: &QueryResultSet, row: usize) -> Option<GridRowSelection> {
        let index = if self.grid_query {
            let local = row.checked_sub(usize::try_from(self.page_offset).ok()?)?;
            if let Some(edit) = self.staged_row_edits.get(&row) {
                return Some(GridRowSelection::Owned(edit.updated.clone()));
            }
            if let Some(insert) = local.checked_sub(set.rows.len()) {
                return self
                    .staged_row_inserts
                    .get(insert)
                    .map(|row| GridRowSelection::Owned(row.values.clone()));
            }
            local
        } else {
            row
        };
        set.rows.get(index)?;
        Some(GridRowSelection::Query {
            rows: set.rows.clone(),
            index,
        })
    }

    fn cell_at(
        &self,
        result: &QueryResultSet,
        order: Vec<usize>,
        (row, col): (usize, usize),
    ) -> Option<GridPick> {
        if !order.contains(&col) {
            return None;
        }
        let values = self.row_selection(result, row)?;
        values.values().get(col)?;
        Some(GridPick {
            order: Arc::new(order),
            columns: Arc::new(result.columns.iter().map(|c| c.name.clone()).collect()),
            values,
            row,
            col,
        })
    }

    pub(super) fn pick_cell(&mut self, pick: &GridPick, extend: bool, cx: &mut Context<Self>) {
        // A click can finish the previous editor and select another field in
        // the same row before GPUI renders the just-staged values. Resolve
        // from the current drafts now, never from the old event closure.
        let mut pick = pick.clone();
        if self.grid_query {
            let results = self.results.lock();
            let Some(set) = results.get(self.selected_result) else {
                return;
            };
            if set.columns.get(pick.col).map(|c| &c.name) != pick.columns.get(pick.col) {
                return;
            }
            let Some(values) = self.row_selection(set, pick.row) else {
                return;
            };
            pick.values = values;
        }
        if pick.col >= pick.values.values().len() {
            return;
        }
        self.select_pick(pick, extend, cx);
    }

    fn select_pick(&mut self, pick: GridPick, extend: bool, cx: &mut Context<Self>) {
        self.inspect_results();
        self.selection_revision = self.selection_revision.wrapping_add(1);
        if !extend {
            self.selected_grid_anchor = None;
        }
        let end = (pick.row, pick.col);
        let anchor = *self.selected_grid_anchor.get_or_insert(end);
        self.selected_grid_range = Some(GridRange::between(anchor, end, &pick.order));
        self.selected_cell = Some(pick);
        cx.notify();
    }

    pub(super) fn begin_cell_edit(
        &mut self,
        row: usize,
        col: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.grid_query
            || self.grid_is_read_only()
            || self.staged_row_deletions.contains_key(&row)
        {
            return;
        }
        let Some(cell) = self
            .selected_cell
            .as_ref()
            .filter(|cell| cell.row == row && cell.col == col)
        else {
            return;
        };
        let Some(value) = cell.values.values().get(col) else {
            return;
        };
        let Some(field) = cell.columns.get(col) else {
            return;
        };
        if self.hidden_columns.contains(field) {
            return;
        }
        if self.session.active.as_ref().is_some_and(|a| {
            self.schema
                .lock()
                .as_ref()
                .and_then(|s| s.columns.iter().find(|c| c.name == *field))
                .is_some_and(|column| import::is_non_importable_column(&a.config.kind, column))
        }) {
            *self.notice.lock() = tr("该字段由数据库生成，不能直接修改").into();
            cx.notify();
            return;
        }
        if matches!(value,DbValue::Bytes(data) if data.len()>1024)
            || matches!(value,DbValue::Text(s)|DbValue::Json(s) if s.len()>8192 || s.contains(['\r','\n']))
        {
            self.show_cell_detail(0, w, cx);
            return;
        }
        let edit = if self.cell_uses_default(cell) {
            "DEFAULT".into()
        } else {
            grid_edit_text(value)
        };
        self.keep_current_table();
        self.editing_cell = Some((row, col));
        self.cell_error = None;
        let input = &self.fields.grid_edit;
        input.update(cx, |input, cx| {
            input.set_value(edit, w, cx);
            input.select_all(w, cx);
        });
        w.focus(&input.read(cx).focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn reveal_grid_column(&self, result: &QueryResultSet, order: &[usize], ci: usize) {
        let viewport = f32::from(self.grid_horizontal_scroll.bounds().size.width);
        let gutter = gutter(result.rows.len());
        if viewport <= gutter || self.frozen_columns.contains(&result.columns[ci].name) {
            return;
        }
        let widths = column_widths(result, &self.column_widths, &self.hidden_columns, viewport);
        let mut pinned = gutter;
        let mut start = 0.;
        for &index in order {
            if index == ci {
                break;
            }
            let name = &result.columns[index].name;
            if self.frozen_columns.contains(name) {
                pinned += widths[name];
            } else {
                start += widths[name];
            }
        }
        if let Some(&width) = widths.get(&result.columns[ci].name) {
            let old = self.grid_horizontal_scroll.offset();
            let next = reveal_column(start, width, -f32::from(old.x), viewport - pinned);
            self.grid_horizontal_scroll
                .set_offset(point(px(-next), old.y));
        }
    }

    fn move_grid_edit(&mut self, backward: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_overlay() || self.editing_cell.is_none() {
            return;
        }
        self.stage_grid_cell_edit(cx);
        if self.editing_cell.is_some() {
            return;
        }
        let Some(mut pick) = self.selected_cell.clone() else {
            return;
        };
        let Some(result) = self.results.lock().get(self.selected_result).cloned() else {
            return;
        };
        let mut order = column_order(&result.columns, &self.hidden_columns, &self.frozen_columns);
        if let Some(active) = self.session.active.as_ref()
            && let Some(schema) = self.schema.lock().as_ref()
        {
            order.retain(|&i| {
                !schema.columns.iter().any(|c| {
                    c.name == pick.columns[i]
                        && import::is_non_importable_column(&active.config.kind, c)
                })
            });
        }
        let next = order
            .iter()
            .position(|&i| i == pick.col)
            .and_then(|i| {
                if backward {
                    i.checked_sub(1)
                } else {
                    Some(i + 1)
                }
            })
            .and_then(|i| order.get(i))
            .copied();
        if let Some(col) = next {
            pick.order = Arc::new(column_order(
                &result.columns,
                &self.hidden_columns,
                &self.frozen_columns,
            ));
            pick.col = col;
            self.reveal_grid_column(&result, &pick.order, col);
            self.pick_cell(&pick, false, cx);
            self.begin_cell_edit(pick.row, col, w, cx);
        } else if let Some(tab) = self.query_tabs.get(self.active_tab_index) {
            w.focus(&tab.presentation.focus, cx);
        }
    }

    fn select_grid_all(&mut self, cx: &mut Context<Self>) {
        if self.has_overlay() || self.editing_cell.is_some() {
            return;
        }
        let Some(result) = self
            .results
            .lock()
            .get(self.selected_result)
            .cloned()
            .map(for_display)
        else {
            return;
        };
        let count = result.rows.len()
            + if self.grid_query {
                self.staged_row_inserts.len()
            } else {
                0
            };
        let first = if self.grid_query {
            self.page_offset as usize
        } else {
            0
        };
        let columns = column_order(&result.columns, &self.hidden_columns, &self.frozen_columns);
        if count == 0 || columns.is_empty() {
            return;
        }
        self.selected_grid_range = Some(GridRange {
            first,
            last: first + count - 1,
            columns,
        });
        cx.notify();
    }

    fn result_key(&mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if self.editing_cell.is_some() {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if modifiers.platform || modifiers.control {
            return;
        }
        let Some(result) = self
            .results
            .lock()
            .get(self.selected_result)
            .cloned()
            .map(for_display)
        else {
            return;
        };
        let order = column_order(&result.columns, &self.hidden_columns, &self.frozen_columns);
        let offset = if self.grid_query {
            self.page_offset as usize
        } else {
            0
        };
        let row_count = result.rows.len()
            + if self.grid_query {
                self.staged_row_inserts.len()
            } else {
                0
            };
        let Some((r, c)) = self.selected_cell.as_ref().map(|p| (p.row, p.col)) else {
            return;
        };
        let mut ri = r.saturating_sub(offset);
        let mut ci = c;
        match key {
            "enter" | "f2" => {
                self.begin_cell_edit(r, c, w, cx);
                cx.stop_propagation();
                return;
            }
            "space" if modifiers.shift => {
                self.show_cell_detail(0, w, cx);
                cx.stop_propagation();
                return;
            }
            "space" => {
                self.toggle_panel(DockPlacement::Right, w, cx);
                cx.stop_propagation();
                return;
            }
            "left" | "right" => {
                ci = match order.iter().position(|&i| i == c) {
                    Some(ix) if key == "left" => order[ix.saturating_sub(1)],
                    Some(ix) => order.get(ix + 1).copied().unwrap_or(c),
                    None => order.first().copied().unwrap_or(c),
                };
            }
            "home" => ci = order.first().copied().unwrap_or(c),
            "end" => ci = order.last().copied().unwrap_or(c),
            "up" => ri = ri.saturating_sub(1),
            "down" => ri = ri.saturating_add(1).min(row_count.saturating_sub(1)),
            _ => return,
        }
        self.reveal_result_cell(&result, order, (ri, ci), modifiers.shift, cx);
        cx.stop_propagation();
    }

    /// The outline and the arrow keys both address the visible page. An empty
    /// result still has column headers to reveal, but no cell to select.
    pub(super) fn reveal_result_cell(
        &mut self,
        result: &QueryResultSet,
        order: Vec<usize>,
        (ri, ci): (usize, usize),
        extend: bool,
        cx: &mut Context<Self>,
    ) {
        if ci >= result.columns.len() || !order.contains(&ci) {
            return;
        }
        self.reveal_grid_column(result, &order, ci);
        let offset = if self.grid_query {
            self.page_offset as usize
        } else {
            0
        };
        let Some(row) = ri.checked_add(offset) else {
            return;
        };
        let Some(pick) = self.cell_at(result, order, (row, ci)) else {
            cx.notify();
            return;
        };
        self.select_pick(pick, extend, cx);
        self.grid_vertical_scroll
            .scroll_to_item(ri, ScrollStrategy::Nearest);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{
        GridRange, SelectionOutline, column_order, for_display, grid_cell_label, holds_decimals,
        holds_numbers, inspector::inspector_value, preferences::colors::Family, reveal_column,
    };
    use crate::db::{Column, QueryResultSet, value::DbValue};

    #[test]
    fn test_should_put_a_header_over_the_numbers_of_its_column() {
        let result = QueryResultSet {
            columns: ["price", "name", "note"]
                .into_iter()
                .map(|s| Column { name: s.into() })
                .collect(),
            rows: Arc::new(vec![
                vec![DbValue::Null, DbValue::Text("a".into()), DbValue::Null],
                vec![DbValue::Int(3), DbValue::Text("b".into()), DbValue::Null],
            ]),
            affected_rows: 0,
        };
        assert!(holds_numbers(&result, 0, None));
        assert!(!holds_numbers(&result, 1, None));
        assert!(!holds_numbers(&result, 2, None));
        assert!(holds_numbers(&result, 2, Some(Family::Decimal)));
    }

    #[test]
    fn test_should_tell_decimals_from_other_texts_with_dots() {
        let column = |values: &[&str]| QueryResultSet {
            columns: vec![Column { name: "sum".into() }],
            rows: Arc::new(
                [vec![DbValue::Null]]
                    .into_iter()
                    .chain(values.iter().map(|v| vec![DbValue::Text((*v).into())]))
                    .collect(),
            ),
            affected_rows: 0,
        };
        assert!(holds_decimals(&column(&["896.00", "-0.50"]), 0));
        for texts in [
            &["1.10", "1.9"][..],
            &["1.2.3"],
            &["a.b"],
            &["12"],
            &[".5"],
            &[],
        ] {
            assert!(!holds_decimals(&column(texts), 0), "{texts:?}");
        }
    }

    #[test]
    fn aliases_use_independent_layout_keys_without_changing_export() {
        let original = QueryResultSet {
            columns: ["id", "id", "id (2)", "id", "name"]
                .into_iter()
                .map(|s| Column { name: s.into() })
                .collect(),
            rows: Arc::new(vec![]),
            affected_rows: 0,
        };
        let display = for_display(original.clone());
        assert_eq!(
            display
                .columns
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["id", "id (3)", "id (2)", "id (4)", "name"]
        );
        assert_eq!(original.columns[1].name, "id");
        assert!(Arc::ptr_eq(&original.rows, &display.rows));
        let order = column_order(
            &display.columns,
            &["id (3)".into()].into(),
            &["id (4)".into()].into(),
        );
        assert_eq!(order, [3, 0, 2, 4]);
        let range = GridRange::between((8, 2), (2, 3), &order);
        assert_eq!((range.first, range.last), (2, 8));
        assert_eq!(range.columns, [3, 0, 2]);
    }

    #[test]
    fn test_should_outline_only_the_outside_edges_even_after_pinning_a_column() {
        let range = GridRange::between((3, 2), (5, 4), &[0, 2, 3, 4, 5]);
        let outline = SelectionOutline::new(&range, &[0, 2, 3, 4, 5]);
        assert!(
            outline
                .cell(4, 3)
                .is_some_and(|e| !e.left && !e.right && !e.top && !e.bottom)
        );
        assert!(
            outline
                .cell(3, 2)
                .is_some_and(|e| e.top && e.left && !e.right)
        );
        assert!(
            outline
                .cell(5, 4)
                .is_some_and(|e| e.bottom && e.right && !e.left)
        );
        assert!(outline.cell(2, 3).is_none());
        assert!(outline.cell(4, 1).is_none());
        let pinned = SelectionOutline::new(&range, &[3, 0, 2, 4, 5]);
        assert!(pinned.cell(4, 3).is_some_and(|e| e.left && e.right));
        assert!(pinned.cell(4, 2).is_some_and(|e| e.left && !e.right));
        assert!(pinned.cell(4, 4).is_some_and(|e| !e.left && e.right));
    }
    #[test]
    fn horizontal_navigation_keeps_the_selection_in_view() {
        assert_eq!(reveal_column(540., 90., 0., 470.), 160.);
        assert_eq!(reveal_column(90., 90., 160., 470.), 90.);
        assert_eq!(reveal_column(200., 90., 160., 470.), 160.);
        assert_eq!(reveal_column(90., 520., 0., 470.), 90.);
    }
    #[test]
    fn cell_preview_is_bounded_but_inspector_remains_complete() {
        let raw = "测试🦀".repeat(1600);
        let value = DbValue::Text(raw.clone());
        let label = grid_cell_label(&value);
        assert_eq!(label.chars().count(), 193);
        assert!(label.ends_with('…'));
        assert_eq!(inspector_value(&value, 0), raw);
        assert!(grid_cell_label(&DbValue::Bytes(vec![0; 1024])).starts_with("1024 B"));
    }
}
