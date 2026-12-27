//! Inspect one principal's direct grants in the current schema. The matrix and
//! a proposed change share an owner, so a preview cannot follow a user switch.
use gpui_kit::component::Selectable as _;

use super::{super::mongo::field, *};
use crate::{
    i18n::{tf, tr},
    studio::access::matrix::{Grant, Matrix, Object, Permission, Scope},
};

const PAGE: usize = 30;

pub(super) struct View {
    data: Matrix,
    offset: usize,
    first_right: usize,
    filter: Entity<InputState>,
    granted_only: bool,
    pending: Option<Permission>,
    previous: Option<FocusHandle>,
}

impl View {
    pub(super) fn reviewing(&self) -> bool {
        self.pending.is_some()
    }

    fn page(&self, cx: &App) -> (usize, usize, Vec<(usize, &Object)>) {
        let keyword = self.filter.read(cx).value().to_lowercase();
        let visible = || {
            self.data.objects.iter().enumerate().filter(|(_, object)| {
                (!self.granted_only || object.any())
                    && (keyword.is_empty() || object.name.to_lowercase().contains(&keyword))
            })
        };
        let total = visible().count();
        let start = self.offset.min(total.saturating_sub(1) / PAGE * PAGE);
        (start, total, visible().skip(start).take(PAGE).collect())
    }
}

impl Studio {
    pub(super) fn open_matrix(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.access.drafting() {
            return;
        }
        let Some(account) = self.access.person().cloned() else {
            return;
        };
        let previous = w.focused(cx);
        let filter = text_input(tr("筛选对象"), "", w, cx);
        cx.subscribe(&filter, |studio, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(matrix) = &mut studio.access.matrix
            {
                matrix.offset = 0;
                cx.notify();
            }
        })
        .detach();
        let db = self.source();
        self.run(
            tr("读取表权限"),
            move |cancel| async move { Matrix::load(&db, account, Scope::Tables, &cancel).await },
            move |studio, data, cx| {
                studio.access.matrix = Some(View {
                    data,
                    offset: 0,
                    first_right: 0,
                    filter,
                    granted_only: false,
                    pending: None,
                    previous,
                });
                cx.notify();
            },
            cx,
        );
    }

    pub(super) fn back_from_matrix(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.busy.is_some() {
            return false;
        }
        let Some(matrix) = &mut self.access.matrix else {
            return false;
        };
        if matrix.pending.take().is_some() {
            w.focus(&self.focus, cx);
        } else if matches!(matrix.data.scope, Scope::Columns(_)) {
            self.change_scope(Scope::Tables, w, cx);
        } else {
            w.focus(matrix.previous.as_ref().unwrap_or(&self.focus), cx);
            self.access.matrix = None;
            if self.access.report.is_none()
                && let Some(i) = self.access.index
            {
                self.load_grants(i, cx);
            }
        }
        self.error = None;
        self.message = None;
        cx.notify();
        true
    }

    fn change_scope(&mut self, scope: Scope, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.access.drafting() {
            return;
        }
        if let Some(view) = &self.access.matrix {
            view.filter
                .update(cx, |input, cx| input.set_value("", w, cx));
        }
        w.focus(&self.focus, cx);
        self.refresh_matrix(Some(scope), None, cx);
    }

    fn refresh_matrix(
        &mut self,
        scope: Option<Scope>,
        applied: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        let Some(matrix) = &self.access.matrix else {
            return;
        };
        let user = matrix.data.user.clone();
        let requested = scope.unwrap_or_else(|| matrix.data.scope.clone());
        let db = self.source();
        self.run(
            tr("更新授权矩阵"),
            move |cancel| async move { Matrix::load(&db, user, requested, &cancel).await },
            move |studio, data, _| {
                if let Some(matrix) = &mut studio.access.matrix {
                    if matrix.data.scope != data.scope {
                        matrix.offset = 0;
                        matrix.first_right = 0;
                        matrix.granted_only = false;
                    }
                    matrix.data = data;
                    studio.access.report = None;
                    studio.message = applied.map(str::to_owned);
                }
            },
            cx,
        );
    }

    fn propose_right(
        &mut self,
        idx: usize,
        right: Option<&'static str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active.config.read_only || self.busy.is_some() {
            return;
        }
        let db = self.source();
        let Some(matrix) = &mut self.access.matrix else {
            return;
        };
        self.message = None;
        self.error = None;
        let proposal = match right {
            Some(right) => matrix.data.propose(&db, idx, right),
            None => matrix.data.remove_option(&db, idx),
        };
        match proposal {
            Ok(pending) => {
                matrix.pending = Some(pending);
                w.focus(&self.focus, cx);
            }
            Err(error) => self.error = Some(error_text(&error)),
        }
        cx.notify();
    }

    fn commit_right(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let readonly = self.active.config.read_only;
        if readonly || self.busy.is_some() {
            return;
        }
        let Some(change) = self.access.matrix.as_ref().and_then(|m| m.pending.clone()) else {
            return;
        };
        let db = self.source();
        let granting = change.granting();
        w.focus(&self.focus, cx);
        self.writing = true;
        self.run(
            tr("核对并提交权限变更"),
            move |cancel| async move { change.apply(&db, readonly, &cancel).await },
            move |studio, (), cx| {
                studio.access.report = None;
                if let Some(matrix) = &mut studio.access.matrix {
                    matrix.pending = None;
                }
                studio.refresh_matrix(
                    None,
                    Some(if granting {
                        tr("已提交授权，以下为最新直接权限")
                    } else {
                        tr("已提交撤销，以下为最新直接权限")
                    }),
                    cx,
                );
            },
            cx,
        );
    }

    fn review_permission(
        &mut self,
        user: String,
        change: Permission,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let grant = change.granting();
        let verb = if grant {
            tr("授予")
        } else if change.right.is_none() || change.alternate {
            tr("移除转授")
        } else {
            // `tr` reads this word as the undo command.
            by_locale("撤销", "Revoke")
        };
        let busy = self.busy.is_some();
        let head = toolbar()
            .child(heading(
                I::ShieldCheck,
                change
                    .right
                    .map_or_else(|| verb.to_owned(), |right| format!("{verb} {right}")),
            ))
            .child(caption(format!("{user}   ·   {}", change.object.name)).truncate());
        let foot = footer()
            .child(
                compact_tool(
                    "matrix-cancel",
                    I::ArrowLeft,
                    tr("返回矩阵"),
                    self.narrow_pane(),
                )
                .disabled(busy)
                .on_click(cx.listener(|s, _, w, cx| {
                    s.back_from_matrix(w, cx);
                })),
            )
            .child(div().flex_1())
            .child(caption(tf!(
                "当前状态 · {}",
                "Current state · {}",
                change.before().label()
            )))
            .child(
                action_btn(
                    "matrix-commit",
                    I::Check,
                    tf!("确认{verb}", "Confirm: {verb}"),
                )
                .when(!grant, |button| button.danger())
                .disabled(busy || self.active.config.read_only)
                .on_click(cx.listener(|s, _, w, cx| s.commit_right(w, cx))),
            );
        column()
            .size_full()
            .child(head)
            .when_some(change.toggle_label(), |p, label| {
                p.child(
                    row().px_4().py_2().gap_2().flex_shrink_0().child(
                        tool("matrix-option", I::ShieldCheck, label)
                            .toggled(change.alternate)
                            .selected(change.alternate)
                            .disabled(busy)
                            .on_click(cx.listener(|studio, _, _, cx| {
                                let db = studio.source();
                                if let Some(change) = studio
                                    .access
                                    .matrix
                                    .as_mut()
                                    .and_then(|m| m.pending.as_mut())
                                {
                                    change.toggle(&db);
                                    cx.notify();
                                }
                            })),
                    ),
                )
            })
            .when_some(change.warning(), |p, note| {
                p.child(
                    caption(note)
                        .px_4()
                        .py_2()
                        .flex_shrink_0()
                        .text_color(warning()),
                )
            })
            .child(self.sql_preview(&change.sql, w, cx))
            .child(foot)
    }

    fn matrix_header(&self, matrix: &View, compact: bool, cx: &Context<Self>) -> Div {
        let busy = self.busy.is_some();
        let choices = Scope::choices(self.kind());
        let back = if matches!(matrix.data.scope, Scope::Columns(_)) {
            tr("返回表权限")
        } else {
            tr("返回账户目录")
        };
        // The filter goes below the account if they do not fit on one line.
        let filter_width = if self.narrow_pane() { 200. } else { 0. };
        self.page_toolbar()
            .child(
                icon_btn("matrix-close", I::ArrowLeft, back)
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.back_from_matrix(w, cx);
                    })),
            )
            .child(
                heading(I::User, matrix.data.user.label())
                    .max_w(rems(if compact { 10. } else { 16. }))
                    .truncate(),
            )
            .child(choice(
                "matrix-scope",
                if self.narrow_pane() {
                    150.
                } else if self.half_width() {
                    119.
                } else {
                    by_locale(136., 160.)
                },
                matrix.data.scope.label(),
                choices.iter().map(|s| s.label().into()).collect(),
                cx,
                move |studio, i, w, cx| {
                    if let Some(scope) = choices.get(i) {
                        studio.change_scope(scope.clone(), w, cx);
                    }
                },
            ))
            .child(field(&matrix.filter, tr("筛选对象"), 0.).min_w(px(filter_width)))
            .child(
                compact_tool(
                    "matrix-granted",
                    I::ShieldCheck,
                    tr("仅已授权"),
                    self.half_width(),
                )
                .selected(matrix.granted_only)
                .toggled(matrix.granted_only)
                .on_click(cx.listener(|s, _, _, cx| {
                    if let Some(m) = &mut s.access.matrix {
                        m.granted_only = !m.granted_only;
                        m.offset = 0;
                        cx.notify();
                    }
                })),
            )
            .child(
                icon_btn("matrix-refresh", I::RefreshCw, tr("刷新授权矩阵"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, _, cx| s.refresh_matrix(None, None, cx))),
            )
    }

    fn grant_cell(
        &self,
        object: &Object,
        index: usize,
        right: &'static str,
        cx: &Context<Self>,
    ) -> Div {
        let state = object.privilege(right);
        let granted = state != Grant::Absent;
        let label = format!("{} · {right} · {}", object.name, state.label());
        let symbol = match state {
            Grant::Absent => I::Minus,
            Grant::Allowed => I::Check,
            Grant::Grantable => I::ShieldCheck,
        };
        let id = SharedString::from(format!("priv-{}-{right}", object.name));
        let button = icon_btn(id, symbol, label)
            .text_color(if granted { accent() } else { muted() })
            .selected(granted)
            .toggled(granted)
            .disabled(self.matrix_locked())
            .on_click(cx.listener(move |s, _, w, cx| s.propose_right(index, Some(right), w, cx)));
        cell(right).child(button)
    }

    fn matrix_locked(&self) -> bool {
        self.busy.is_some()
            || self.active.config.read_only
            || self.access.matrix.as_ref().is_none_or(|m| m.data.view_only)
    }

    fn object_cell(&self, scope: &Scope, index: usize, object: &Object, cx: &Context<Self>) -> Div {
        let mut entry = row().gap_1().flex_1();
        let name = object.name.clone();
        entry = entry.child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .text_color(ink())
                .truncate()
                .child(name.clone()),
        );
        if object.shared_option && !matches!(scope, Scope::Columns(_)) {
            let id = SharedString::from(format!("option-{name}"));
            entry = entry.child(
                icon_btn(
                    id,
                    I::ShieldCheck,
                    tf!(
                        "{name} · 取消共享转授权限…",
                        "{name} · remove shared grant option…"
                    ),
                )
                .when(!self.matrix_locked(), |b| b.text_color(accent()))
                .disabled(self.matrix_locked())
                .on_click(cx.listener(move |s, _, w, cx| s.propose_right(index, None, w, cx))),
            );
        }
        if *scope == Scope::Tables {
            if self.active.driver.postgres_pool().is_some() && !self.views.contains(&name) {
                let id = SharedString::from(format!("policies-{name}"));
                let table = name.clone();
                entry = entry.child(
                    icon_btn(
                        id,
                        I::Shield,
                        tf!(
                            "{name} · 行级安全策略",
                            "{name} · row-level security policies"
                        ),
                    )
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(move |studio, _, w, cx| {
                        studio.open_policies(table.clone(), w, cx)
                    })),
                );
            }
            let id = SharedString::from(format!("columns-{name}"));
            entry = entry.child(
                icon_btn(
                    id,
                    I::Columns3,
                    tf!("{name} · 查看列权限", "{name} · view column permissions"),
                )
                .disabled(self.busy.is_some())
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.change_scope(Scope::Columns(name.clone()), w, cx)
                })),
            );
        }
        entry
    }

    pub(super) fn matrix_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(matrix) = &self.access.matrix else {
            return div();
        };
        if let Some(pending) = &matrix.pending {
            return self.review_permission(matrix.data.user.label(), pending.clone(), w, cx);
        }
        let scope = &matrix.data.scope;
        let database_note = self
            .kind()
            .engine()
            .accounts()
            .and_then(|accounts| accounts.rules().database_note);
        let all = scope.rights(self.kind());
        let per_page = if self.narrow_pane() {
            2
        } else if self.half_width() {
            3
        } else if all.len() > 12 {
            if compact { 3 } else { 5 }
        } else if compact {
            4
        } else {
            7
        };
        let first = matrix.first_right.min(all.len().saturating_sub(1)) / per_page * per_page;
        let last = first.saturating_add(per_page).min(all.len());
        let rights = all.get(first..last).unwrap_or_default();
        let label = if let Scope::Columns(name) = scope {
            tf!("{name} · 列", "{name} · columns")
        } else {
            scope.label().to_owned()
        };
        let mut titles = grid_row()
            .bg(hover())
            .child(caption(label).truncate().flex_1());
        for &right in rights {
            titles = titles.child(cell(right).child(caption(right).font_semibold()));
        }
        let (start, total, visible) = matrix.page(cx);
        let end = start.saturating_add(visible.len());
        let contents = if visible.is_empty() {
            blank(
                I::Table,
                tr("无匹配对象"),
                tr("可调整筛选条件或检查当前连接的可见范围。"),
            )
        } else {
            let mut items = column();
            for (idx, object) in visible {
                let name = self.object_cell(scope, idx, object, cx);
                let mut line = grid_row().child(name);
                for &right in rights {
                    line = line.child(self.grant_cell(object, idx, right, cx));
                }
                items = items.child(line);
            }
            scroll_body(items)
        };
        let summary = if total == 0 {
            tr("0 项").to_owned()
        } else {
            tf!(
                "{}–{end} / {total} 项",
                "{}–{end} / {total} items",
                start.saturating_add(1)
            )
        };
        let controls = footer()
            .child(
                icon_btn("matrix-rows-prev", I::ChevronLeft, tr("上一页对象"))
                    .disabled(start == 0)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.matrix_page(start.saturating_sub(PAGE), first, cx)
                    })),
            )
            .child(caption(summary))
            .child(
                icon_btn("matrix-rows-next", I::ChevronRight, tr("下一页对象"))
                    .disabled(end >= total)
                    .on_click(cx.listener(move |s, _, _, cx| s.matrix_page(end, first, cx))),
            )
            .child(div().flex_1())
            .when(all.len() > per_page, |bar| {
                bar.child(
                    icon_btn("matrix-cols-prev", I::ChevronLeft, tr("上一组权限"))
                        .disabled(first == 0)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.matrix_page(start, first.saturating_sub(per_page), cx)
                        })),
                )
                .child(caption(tf!(
                    "权限 {}–{last} / {}",
                    "Permissions {}–{last} / {}",
                    first.saturating_add(1),
                    all.len()
                )))
                .child(
                    icon_btn("matrix-cols-next", I::ChevronRight, tr("下一组权限"))
                        .disabled(last >= all.len())
                        .on_click(cx.listener(move |s, _, _, cx| s.matrix_page(start, last, cx))),
                )
            });
        let narrow = self.narrow_pane();
        // In a narrow pane the note goes below the symbols.
        let note_width = if narrow { 300. } else { 0. };
        let mut legend = row()
            .flex_shrink_0()
            .when(narrow, |legend| legend.flex_wrap())
            .gap_2()
            .px_4()
            .py_2()
            .child(glyph(I::Check, 14.).text_color(accent()))
            .child(caption(tr("已授权")))
            .child(glyph(I::ShieldCheck, 14.).text_color(accent()))
            .child(caption(tr("可转授")))
            .when(!narrow, |legend| legend.child(separator()))
            .child(
                caption(match scope {
                    Scope::Columns(_) => tr("仅显示直接列授权，表权限可能包含整列。"),
                    Scope::Database if database_note.is_some() => database_note.map_or("", tr),
                    Scope::Tables if self.active.driver.postgres_pool().is_some() => {
                        tr("直接表授权。盾牌管理行安全，列图标查看列权限。")
                    }
                    Scope::Tables => tr("仅显示直接表授权。点击列图标查看列权限。"),
                    _ => tr("仅显示直接授权，不计算继承、默认及所有者权限。"),
                })
                .flex_1()
                .min_w(px(note_width)),
            );
        if self.active.config.read_only || matrix.data.view_only {
            legend = legend.child(caption(tr("只读")).text_color(warning()));
        }
        column()
            .size_full()
            .child(self.matrix_header(matrix, compact, cx))
            .child(legend)
            .child(titles)
            .child(contents)
            .child(controls)
    }

    fn matrix_page(&mut self, offset: usize, first_right: usize, cx: &mut Context<Self>) {
        if let Some(m) = &mut self.access.matrix {
            m.offset = offset;
            m.first_right = first_right;
            cx.notify();
        }
    }
}

fn grid_row() -> Div {
    row()
        .w_full()
        .px_4()
        .h_9()
        .flex_shrink_0()
        .border_b_1()
        .border_color(hairline())
}
fn cell(right: &str) -> Div {
    let width = match right.len() {
        0..=10 => 5.7,
        11..=15 => 7.8,
        _ => 12.5,
    };
    row().w(rems(width)).flex_shrink_0().justify_center()
}
