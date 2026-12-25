//! Browse one authentication database at a time, with a focused account.
use super::*;
use crate::i18n::{tf, tr};

impl Studio {
    pub(super) fn accounts_toolbar(&self, compact: bool, cx: &Context<Self>) -> Div {
        let state = &self.access.native;
        let mut bar = self.page_toolbar();
        // The filter goes below the realm if they do not fit on one line.
        let filter_width = if self.narrow_pane() { 150. } else { 0. };
        if let (Some(Realm::Mongo(base)), Some(Realm::Mongo(realm))) =
            (&state.connected, &state.realm)
            && base != "admin"
        {
            let origins = [base.clone(), "admin".to_owned()];
            let vals = origins.to_vec();
            bar = bar.child(choice(
                "users-realm",
                if self.narrow_pane() {
                    130.
                } else if compact {
                    168.
                } else {
                    217.
                },
                realm.clone(),
                vals,
                cx,
                move |s, i, w, cx| {
                    if let Some(database) = origins.get(i) {
                        let target = Realm::Mongo(database.clone());
                        if s.access.native.realm.as_ref() != Some(&target) {
                            s.access.native.realm = Some(target);
                            s.access.native.directory = None;
                            s.access.offset = 0;
                            s.access
                                .filter
                                .update(cx, |input, cx| input.set_value("", w, cx));
                            s.read_users(None, None, cx);
                        }
                    }
                },
            ));
        } else if let Some(realm) = &state.realm {
            bar = bar.child(heading(I::ShieldCheck, realm.label()));
        }
        bar.child(field(&self.access.filter, tr("筛选用户"), 0.).min_w(px(filter_width)))
            .child(
                icon_btn("users-reload", I::RefreshCw, tr("刷新账户目录"))
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(|s, _, _, cx| s.read_users(None, None, cx))),
            )
            .child(
                if self.narrow_pane() {
                    icon_btn("users-create", I::Plus, tr("新建用户…")).primary()
                } else {
                    action_btn("users-create", I::Plus, tr("新建用户…"))
                }
                .disabled(self.account_locked())
                .on_click(cx.listener(|s, _, w, cx| s.start_account(Mode::Create, w, cx))),
            )
    }

    pub(super) fn account_list(&self, compact: bool, cx: &Context<Self>) -> Div {
        let state = &self.access.native;
        let names = state.visible(&value(&self.access.filter, cx).to_lowercase());
        let total = names.len();
        let start = self
            .access
            .offset
            .min(total.saturating_sub(1) / PER_PAGE * PER_PAGE);
        let end = start.saturating_add(PER_PAGE).min(total);
        let mut list = column().p_1().gap_1();
        for name in names.iter().skip(start).take(PER_PAGE).copied() {
            let chosen = state.account().is_some_and(|u| u.name == name);
            let target = name.to_owned();
            let text = row()
                .w_full()
                .gap_2()
                .child(glyph(I::User, 14.))
                .child(cell(0., target.clone()));
            list =
                list.child(
                    Button::new(SharedString::from(format!("user-select-{name}")))
                        .ghost()
                        .small()
                        .w_full()
                        .h_8()
                        .px_2()
                        .flex_shrink_0()
                        .accessibility_label(target.clone())
                        .tooltip(target.clone())
                        .disabled(self.busy.is_some())
                        .selected(chosen)
                        .toggled(chosen)
                        .when(chosen, |b| b.bg(selected()).text_color(accent()))
                        .child(text)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.read_users(Some(target.clone()), None, cx)
                        })),
                );
        }
        if total == 0 {
            list = list.child(caption(tr("无匹配用户")).p_3());
        }
        let header = table_header()
            .px_2()
            .gap_1()
            .child(cell(0., tf!("用户  {total}", "Users  {total}")))
            .child(
                icon_btn("users-prev", I::ChevronLeft, tr("上一页用户"))
                    .disabled(start == 0 || self.busy.is_some())
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.access.offset = start.saturating_sub(PER_PAGE);
                        cx.notify();
                    })),
            )
            .child(
                icon_btn("users-next", I::ChevronRight, tr("下一页用户"))
                    .disabled(end >= total || self.busy.is_some())
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.access.offset = end;
                        cx.notify();
                    })),
            );
        self.list_pane(if compact { 184. } else { 240. })
            .child(header)
            .child(side_list(list, paper()))
    }

    pub(super) fn user_detail(&self, person: &Account, compact: bool, cx: &Context<Self>) -> Div {
        let locked = self.account_locked() || person.protected;
        let header = toolbar()
            .gap_2()
            .child(glyph(I::User, 16.).text_color(accent()))
            .child(cell(0., person.name.clone()).font_semibold())
            .when(person.protected, |b| b.child(caption(tr("受保护"))))
            .child(
                compact_tool(
                    "users-reset",
                    I::KeyRound,
                    tr("重置密码…"),
                    self.half_width(),
                )
                .disabled(locked)
                .on_click(cx.listener(|s, _, w, cx| s.start_account(Mode::Password, w, cx))),
            )
            .child(
                icon_btn("users-remove", I::Trash, tr("删除用户…"))
                    .disabled(locked)
                    .on_click(cx.listener(|s, _, w, cx| s.start_account(Mode::Remove, w, cx))),
            );
        let mut body = column();
        match &person.details {
            Details::Redis(user) => {
                let active = user.active;
                let show = table_header()
                    .child(glyph(I::CircleDot, 12.).text_color(if active {
                        accent()
                    } else {
                        muted()
                    }))
                    .child(div().child(if active {
                        tr("已启用")
                    } else {
                        tr("已停用")
                    }))
                    .child(separator())
                    .child(cell(
                        0.,
                        if user.has_password {
                            tr("密码认证")
                        } else {
                            tr("未设置密码或免密")
                        },
                    ))
                    .child(
                        tool(
                            "users-active",
                            I::CircleStop,
                            if active {
                                tr("停用…")
                            } else {
                                tr("启用…")
                            },
                        )
                        .disabled(locked || (!active && !user.has_password))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.start_account(Mode::Active(!active), w, cx)
                        })),
                    );
                body = body
                    .child(show)
                    .child(permissions_header(
                        tr("ACL 规则"),
                        tool("users-rules", I::Pencil, tr("编辑权限…"))
                            .disabled(locked || !user.editable_rules())
                            .on_click(
                                cx.listener(|s, _, w, cx| s.start_account(Mode::Rules, w, cx)),
                            ),
                    ))
                    .child(rules_summary(&user.rules));
                if user.selectors != 0 {
                    body = body.child(section().child(caption(tf!(
                        "另有 {} 个选择器，仅显示基础规则。",
                        "{} more selectors exist. Only the base rules are shown.",
                        user.selectors
                    ))));
                } else if !user.editable_rules() {
                    body = body.child(
                        section().child(caption(tr("此规则格式不支持安全回写，已停用权限编辑。"))),
                    );
                }
            }
            Details::Mongo(user) => {
                if !user.mechanisms.is_empty() {
                    body =
                        body.child(table_header().child(cell(0., user.mechanisms.join("  ·  "))));
                }
                body = body.child(permissions_header(
                    &tf!("直接角色  {}", "Direct roles  {}", user.roles.len()),
                    tool("users-grant", I::Plus, tr("授予角色…"))
                        .disabled(locked)
                        .on_click(cx.listener(|s, _, w, cx| s.start_account(Mode::Grant, w, cx))),
                ));
                if user.roles.is_empty() {
                    body = body.child(table_row().child(caption(tr("没有直接授予的角色"))));
                }
                for role in &user.roles {
                    let role = role.clone();
                    let title = role.label();
                    let id = SharedString::from(format!("role-revoke-{title}"));
                    body = body.child(
                        table_row().child(cell(0., title.clone())).child(
                            icon_btn(
                                id,
                                I::Trash,
                                tf!("撤销角色 {title}…", "Revoke role {title}…"),
                            )
                            .disabled(locked)
                            .on_click(cx.listener(
                                move |s, _, w, cx| {
                                    s.start_account(Mode::Revoke(role.clone()), w, cx)
                                },
                            )),
                        ),
                    );
                }
            }
        }
        if person.protected {
            body = body.child(section().child(caption(if compact {
                tr("当前登录用户或保留账户仅可查看。")
            } else {
                tr("为避免失去访问权限，当前登录用户或保留账户仅可查看。")
            })));
        }
        column()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(header)
            .child(scroll_body(body))
    }
}

fn permissions_header(title: &str, action: Button) -> Div {
    table_row()
        .h_11()
        .child(cell(0., title.to_owned()).font_medium())
        .child(action)
}

pub(super) fn rules_summary(rules: &Rules) -> Div {
    let mut rows = column().gap_3().px_4().py_3().flex_shrink_0();
    for (label, text) in [
        (tr("命令"), rules.commands()),
        (tr("键范围"), rules.keys()),
        (tr("频道"), rules.channels()),
    ] {
        rows = rows.child(column().gap_1().child(caption(label)).child(
            div().text_sm().text_color(ink()).child(if text.is_empty() {
                tr("无").to_owned()
            } else {
                text.to_owned()
            }),
        ));
    }
    rows
}
