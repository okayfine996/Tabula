use dbtools::{
    access::{self, Action, Principal, Principals, statement::Statement},
    monitor::Report,
};
use gpui_kit::component::tooltip::Tooltip;

use super::*;
use crate::{
    engine::GRANT_LIMIT,
    i18n::{by_locale, tf, tr},
    studio::access::accounts::Realm,
};
/// How wide the columns of the grants are. The object takes the rest.
const SCOPE_WIDTH: f32 = 64.;
const RIGHT_WIDTH: f32 = 116.;
const GRANTABLE_WIDTH: f32 = 70.;

mod accounts;
mod login;
mod matrix;
mod policy;

pub(super) struct Access {
    native: accounts::Accounts,
    login: Option<login::LoginForm>,
    matrix: Option<matrix::View>,
    policy: Option<policy::Panel>,
    select_after: Option<String>,
    people: Option<Principals>,
    index: Option<usize>,
    report: Option<Report>,
    filter: Entity<InputState>,
    role: Entity<InputState>,
    action: Action,
    table: String,
    rights: BTreeSet<String>,
    grant_option: bool,
    offset: usize,
    report_page: usize,
}
impl Access {
    pub fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        let filter = text_input(tr("筛选用户或角色"), "", w, cx);
        cx.subscribe(&filter, |s, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                s.access.offset = 0;
                cx.notify()
            }
        })
        .detach();
        Self {
            native: accounts::Accounts::default(),
            login: None,
            matrix: None,
            policy: None,
            select_after: None,
            people: None,
            index: None,
            report: None,
            filter,
            role: text_input(tr("角色名称"), "", w, cx),
            action: Action::Grants,
            table: String::new(),
            rights: BTreeSet::new(),
            grant_option: false,
            offset: 0,
            report_page: 0,
        }
    }
    pub(super) fn showing_login(&self) -> bool {
        self.login.is_some()
    }

    pub(super) fn drafting(&self) -> bool {
        self.native.drafting()
            || self.login.is_some()
            || self.matrix.as_ref().is_some_and(matrix::View::reviewing)
            || self.policy.as_ref().is_some_and(policy::Panel::drafting)
    }

    pub(super) fn leave(&mut self) {
        self.policy = None;
        self.matrix = None;
    }

    fn person(&self) -> Option<&Principal> {
        self.people.as_ref()?.entries.get(self.index?)
    }
}
impl Studio {
    pub(super) fn init_access(&mut self, cx: &mut Context<Self>) {
        if let Some(realm) = Realm::connected(&self.source()) {
            self.init_native_accounts(realm, cx);
            return;
        }
        if self.access.people.is_none() {
            self.load_accounts(cx)
        } else if self.access.report.is_none()
            && let Some(i) = self.access.index
        {
            self.load_grants(i, cx);
        }
    }
    fn load_accounts(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let updated = self.access.select_after.take();
        let account = updated
            .clone()
            .or_else(|| self.access.person().map(Principal::label));
        let user = self.active.config.username.clone().unwrap_or_default();
        let db = self.source();
        self.access.people = None;
        self.access.report = None;
        self.access.index = None;
        self.access.table = self.table.clone();
        self.access.action = Action::Grants;
        self.run(
            tr("读取账户目录"),
            move |cancel| async move {
                let users = access::list(&db).await?;
                dbtools::check_cancel(&cancel)?;
                Ok(users)
            },
            move |s, users, cx| {
                let current = users
                    .entries
                    .iter()
                    .position(|p| account.as_ref().is_some_and(|name| &p.label() == name))
                    .or_else(|| users.entries.iter().position(|p| p.name == user))
                    .or_else(|| (!users.entries.is_empty()).then_some(0));
                if users.limited {
                    s.message = Some(tr("当前权限仅可读取登录账户").into())
                }
                s.access.people = Some(users);
                if let Some(i) = current {
                    s.access.offset = i / 50 * 50;
                    s.load_grants(i, cx);
                }
                if let Some(name) = updated {
                    s.message = Some(tf!(
                        "已提交 {name} 的账户变更",
                        "Account change for {name} submitted"
                    ));
                }
            },
            cx,
        )
    }
    fn load_grants(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let db = self.source();
        let a = &mut self.access;
        a.report = None;
        a.index = Some(i);
        a.action = Action::Grants;
        a.report_page = 0;
        a.rights.clear();
        let Some(principal) = a.person().cloned() else {
            return;
        };
        self.run(
            tr("读取账户权限"),
            move |cancel| async move {
                let permissions = principal.grants(&db).await?;
                dbtools::check_cancel(&cancel)?;
                Ok(permissions)
            },
            |s, r, _| {
                if s.access.people.as_ref().is_some_and(|p| p.limited) {
                    s.message = Some(
                        if s.active.driver.oracle().is_some() {
                            tr("缺少管理视图的查询权限，仅显示用户名")
                        } else {
                            tr("账户目录不可用，仅显示当前登录账户")
                        }
                        .into(),
                    );
                }
                s.access.report = Some(r)
            },
            cx,
        )
    }
    fn principals(&self, compact: bool, cx: &Context<Self>) -> Div {
        let a = &self.access;
        let needle = a.filter.read(cx).value().to_lowercase();
        let visible = a
            .people
            .iter()
            .flat_map(|p| p.entries.iter())
            .enumerate()
            .filter(|(_, u)| needle.is_empty() || u.label().to_lowercase().contains(&needle))
            .collect::<Vec<_>>();
        let n = visible.len();
        let offset = a.offset.min(n.saturating_sub(1) / 50 * 50);
        let mut body = column().p_2().gap_1();
        for &(i, user) in visible.iter().skip(offset).take(50) {
            body = body.child(
                choice_chip(("grant-person", i), a.index == Some(i))
                    .w_full()
                    .h(px(34.))
                    .gap_2()
                    .child(glyph(
                        if user.category == "角色" {
                            I::ShieldCheck
                        } else {
                            I::User
                        },
                        15.,
                    ))
                    .child(cell(0., user.label()))
                    .on_click(cx.listener(move |s, _, _, cx| s.load_grants(i, cx))),
            );
        }
        self.list_pane(if compact { 186. } else { 231. })
            .bg(panel())
            .child(
                div()
                    .p_2()
                    .child(text_field(&a.filter).aria_label(tr("筛选用户或角色"))),
            )
            .child(side_list(body, panel()))
            .child(
                row()
                    .px_3()
                    .h(px(40.))
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(line())
                    .child(caption(tf!("{n} 项", "Items: {n}")))
                    .child(div().flex_1())
                    .when(n > 50, |r| {
                        r.child(
                            icon_btn("account-prev", I::ChevronLeft, tr("上页"))
                                .disabled(offset == 0)
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.access.offset = offset.saturating_sub(50);
                                    cx.notify()
                                })),
                        )
                        .child(
                            icon_btn("account-next", I::ChevronRight, tr("下页"))
                                .disabled(offset + 50 >= n)
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.access.offset = offset + 50;
                                    cx.notify()
                                })),
                        )
                    }),
            )
    }
    fn grants(&self, cx: &Context<Self>) -> Div {
        let a = &self.access;
        let Some(report) = &a.report else {
            return blank(
                I::ShieldCheck,
                tr("用户与权限"),
                tr("请选择账户。读取服务器目录需要相应的系统权限。"),
            );
        };
        let n = report.rows.len();
        let offset = a.report_page * 50;
        let narrow = self.narrow_pane();
        let mut lines = column();
        for (i, row) in report.rows.iter().enumerate().skip(offset).take(50) {
            lines = lines.child(grant_row(i, row, narrow, cx));
        }
        // Some servers list their grants as statements.
        let header = (n > 0 && report.fields.len() == 4).then(|| {
            // SQL Server says whether a permission is granted or denied.
            let state = report.fields.get(3).is_some_and(|name| name == "state");
            table_header()
                .when(!narrow, |head| head.child(cell(SCOPE_WIDTH, tr("类型"))))
                .child(cell(0., tr("对象")))
                .child(cell(RIGHT_WIDTH, by_locale("权限", "Privilege")))
                .child(cell(
                    GRANTABLE_WIDTH,
                    if state { tr("状态") } else { tr("可转授") },
                ))
                .child(div().w(px(28.)).flex_shrink_0())
        });
        let foot = row()
            .px_3()
            .gap_1()
            .h(px(39.))
            .flex_shrink_0()
            .border_t_1()
            .border_color(line())
            .child(footer_note(if n < GRANT_LIMIT {
                tf!(
                    "{n} 条可见授权 · 不含全部继承权限",
                    "{n} visible grants · not all inherited permissions are included"
                )
            } else {
                tf!(
                    "只显示前 {n} 条授权 · 不含全部继承权限",
                    "Only the first {n} grants · not all inherited permissions are included"
                )
            }))
            .when(n > 50, |r| {
                r.child(
                    icon_btn("grant-prev", I::ChevronLeft, tr("上页"))
                        .disabled(offset == 0)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.access.report_page = s.access.report_page.saturating_sub(1);
                            cx.notify()
                        })),
                )
                .child(caption(format!("{} / {}", offset / 50 + 1, n.div_ceil(50))))
                .child(
                    icon_btn("grant-next", I::ChevronRight, tr("下页"))
                        .disabled(offset + 50 >= n)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.access.report_page += 1;
                            cx.notify()
                        })),
                )
            })
            .child(
                tool("access-csv", I::Download, "CSV")
                    .disabled(n == 0)
                    .on_click(cx.listener(|s, _, _, cx| {
                        if let Some(data) = s.access.report.as_ref().map(Report::csv) {
                            match data {
                                Ok(data) => s.save_text("grants.csv", data, cx),
                                Err(e) => {
                                    s.error = Some(e.to_string());
                                    cx.notify()
                                }
                            }
                        }
                    })),
            );
        column()
            .h_full()
            .flex_1()
            .overflow_hidden()
            .children(header)
            .child(if n == 0 {
                blank(
                    I::ShieldCheck,
                    tr("没有可见的直接授权"),
                    tr("可见范围受当前登录账户权限限制。"),
                )
            } else {
                scroll_body(lines)
            })
            .child(foot)
    }
    pub(super) fn access_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if let Some(form) = &self.access.login {
            return self.login_body(form, cx);
        }
        if self.access.policy.is_some() {
            return self.policy_body(compact, w, cx);
        }
        if self.access.matrix.is_some() {
            return self.matrix_body(compact, w, cx);
        }
        if self.access.native.connected() {
            return self.native_accounts(compact, cx);
        }
        let a = &self.access;
        let narrow = self.narrow_pane();
        let actions = Action::available(self.kind());
        let who = if a.action == Action::CreateRole {
            heading(I::ShieldCheck, tr("创建角色"))
        } else if let Some(user) = a.person() {
            row()
                .gap_2()
                .flex_1()
                .min_w_0()
                .child(
                    // The name matters more than the attributes, so those give way first.
                    heading(I::User, user.label())
                        .map(|name| {
                            if narrow {
                                name.min_w_0()
                            } else {
                                name.flex_shrink_0().max_w(relative(0.7))
                            }
                        })
                        .truncate(),
                )
                .when(!narrow, |who| {
                    who.child(caption(user.detail.clone()).truncate())
                })
        } else {
            caption(tr("请选择用户"))
        };
        let top = toolbar()
            .child(choice(
                "grant-verb",
                if compact { 151. } else { 185. },
                a.action.label(),
                actions.iter().map(|a| a.label().into()).collect(),
                cx,
                move |s, i, w, cx| {
                    s.error = None;
                    s.access.action = actions[i];
                    s.access.role.update(cx, |t, cx| t.set_value("", w, cx));
                    s.access.rights.clear();
                },
            ))
            .child(who.flex_1().min_w_0());
        let top = self.sql_management_buttons(top, compact, cx).child(
            icon_btn("refresh-users", I::RefreshCw, tr("刷新账户目录"))
                .disabled(self.busy.is_some())
                .on_click(cx.listener(|s, _, _, cx| s.load_accounts(cx))),
        );
        let list = self.principals(compact, cx);
        let mut root = column().flex_1().overflow_hidden().child(top);
        if a.action == Action::Grants {
            return root.child(
                self.split_panes()
                    .overflow_hidden()
                    .child(list)
                    .child(self.grants(cx)),
            );
        }
        let mut controls = section().flex_shrink_0();
        match a.action {
            Action::Grant | Action::Revoke | Action::Deny => {
                let names = self.objects.clone();
                // The box of the first right lines up with the text above it.
                let mut perms = row().gap_1().flex_wrap().ml_neg_2();
                for (i, &right) in access::rights(self.kind()).iter().enumerate() {
                    perms = perms.child(
                        switch(("grant-right", i), right, a.rights.contains(right)).on_click(
                            cx.listener(move |s, _, _, cx| {
                                if !s.access.rights.remove(right) {
                                    s.access.rights.insert(right.into());
                                }
                                cx.notify()
                            }),
                        ),
                    );
                }
                controls = controls
                    .child(row().gap_2().child(caption(tr("表或视图"))).child(choice(
                        "perm-table",
                        210.,
                        a.table.clone(),
                        names.clone(),
                        cx,
                        move |s, i, _, _| s.access.table = names[i].clone(),
                    )))
                    .child(perms)
                    .when(a.action == Action::Grant, |c| {
                        c.child(
                            leading_switch(
                                "grant-option",
                                tr("可转授 (WITH GRANT OPTION)"),
                                a.grant_option,
                            )
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.access.grant_option = !s.access.grant_option;
                                cx.notify()
                            })),
                        )
                    });
            }
            Action::AddMember | Action::RemoveMember | Action::CreateRole => {
                let options = a
                    .people
                    .iter()
                    .flat_map(|p| &p.entries)
                    .filter(|p| p.category == "角色")
                    .map(|p| p.name.clone())
                    .collect::<Vec<_>>();
                controls = controls.child(
                    row()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .child(text_field(&a.role).aria_label(tr("角色名称"))),
                        )
                        .when(a.action != Action::CreateRole && !options.is_empty(), |r| {
                            r.child(choice(
                                "member-role",
                                142.,
                                tr("选择角色"),
                                options.clone(),
                                cx,
                                move |s, i, w, cx| {
                                    s.access
                                        .role
                                        .update(cx, |t, cx| t.set_value(options[i].clone(), w, cx));
                                },
                            ))
                        }),
                );
            }
            _ => {
                controls = controls.child(caption(tr(
                    "请核对目标账户及依赖该账户的应用，确保仍有可用的管理账户。"
                )))
            }
        }
        let generated = access::sql_with_options(
            &self.source(),
            a.action,
            a.person(),
            &a.table,
            &a.rights,
            &a.role.read(cx).value(),
            a.grant_option,
        );
        let preview = match &generated {
            Ok(sql) => self.sql_preview(sql, w, cx),
            Err(err) => blank(I::ShieldCheck, tr("权限变更预览"), &err.to_string()),
        };
        root = root.child(
            self.split_panes().overflow_hidden().child(list).child(
                column()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .child(controls)
                    .child(preview),
            ),
        );
        root.child(self.sql_actions(generated.ok(), "access.sql", cx))
    }
}
/// One grant: in columns if the server names its parts, or else as the statement. In a narrow
/// pane the kind of the object goes below its name.
fn grant_row(i: usize, values: &[String], narrow: bool, cx: &Context<Studio>) -> Div {
    let copy = values.join("  ·  ");
    let line = row()
        .w_full()
        .flex_shrink_0()
        .px_4()
        .py_1()
        .gap_2()
        .border_b_1()
        .border_color(hairline());
    let line = if let [scope, object, right, grantable] = values {
        let full = SharedString::from(object.clone());
        let name = if narrow {
            stacked(object.clone(), scope.clone())
        } else {
            cell(0., object.clone()).min_w_0()
        };
        line.when(!narrow, |line| {
            line.child(cell(SCOPE_WIDTH, scope.clone()).text_color(muted()))
        })
        .child(
            name.id(("grant-object", i))
                .tooltip(move |w, cx| Tooltip::new(full.clone()).build(w, cx)),
        )
        .child(
            cell(RIGHT_WIDTH, right.clone())
                .text_size(px(12.))
                .font_family(mono_font()),
        )
        .child(cell(GRANTABLE_WIDTH, grantable_label(grantable)).text_color(subtext()))
    } else if let [text] = values
        && let Some(grant) = Statement::parse(text)
    {
        line.child(statement_text(&grant))
    } else {
        line.child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(mono_font())
                .child(copy.clone()),
        )
    };
    line.child(
        icon_btn(("copy-grant", i), I::Copy, tr("复制授权"))
            .on_click(cx.listener(move |_, _, _, cx| cx.write_to_clipboard(copy.clone().into()))),
    )
}

/// A grant that the server lists as a statement: what it is for, above what it allows.
fn statement_text(grant: &Statement) -> Div {
    let target = match grant.object.as_deref() {
        Some("*.*") => by_locale("所有数据库", "All databases").to_owned(),
        Some("*") => by_locale("整个服务器", "Whole server").to_owned(),
        Some(object) => object.to_owned(),
        None => by_locale("角色", "Role").to_owned(),
    };
    column()
        .flex_1()
        .min_w_0()
        .py_1()
        .gap_1()
        .child(
            row()
                .gap_2()
                .child(div().min_w_0().font_medium().child(target))
                .when(grant.grantable, |r| {
                    r.child(caption(tr("可转授")).flex_shrink_0())
                }),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(subtext())
                .child(grant.rights.join(", ")),
        )
}

/// Servers answer yes or no in different ways. Any other text says more than that.
fn grantable_label(value: &str) -> SharedString {
    if value.eq_ignore_ascii_case("yes") || value.eq_ignore_ascii_case("true") {
        tr("是").into()
    } else if value.eq_ignore_ascii_case("no") || value.eq_ignore_ascii_case("false") {
        "—".into()
    } else {
        value.to_owned().into()
    }
}
