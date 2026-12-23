use super::*;
use crate::i18n::{tf, tr};

impl Workspace {
    pub(in crate::ui) fn list_odbc_sources(&mut self, cx: &mut Context<Self>) {
        let revision = self.form_revision;
        let runtime = self.runtime.clone();
        self.odbc_sources.clear();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(crate::engine::odbc::driver::sources())
                .await
                .and_then(|v| v);
            let _ = this.update(cx, |s, cx| {
                if revision != s.form_revision
                    || s.connection_form_kind.info().form != FormKind::Dsn
                {
                    return;
                }
                match result {
                    Ok(sources) => s.odbc_sources = sources,
                    Err(e) => {
                        s.overlay_feedback = Some(tf!(
                            "读取 DSN 列表失败 · {e}",
                            "Could not read the DSN list · {e}"
                        ))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn odbc_uri(&self, cx: &App) -> anyhow::Result<String> {
        let dsn = value(&self.fields.connection_database, cx);
        crate::config::connection::validate_dsn(dsn.trim())?;
        let mut uri = url::Url::parse("odbc://localhost")?;
        uri.set_path(&dsn.trim().replace('%', "%25"));
        let user = value(&self.fields.connection_user, cx);
        let password = value(&self.fields.connection_password, cx);
        uri.set_username(&user.trim().replace('%', "%25"))
            .map_err(|_| anyhow::anyhow!(tr("用户名无效")))?;
        if !password.is_empty() {
            uri.set_password(Some(&password.replace('%', "%25")))
                .map_err(|_| anyhow::anyhow!(tr("密码无效")))?;
        }
        let schema = value(&self.fields.connection_host, cx);
        if !schema.trim().is_empty() {
            uri.query_pairs_mut().append_pair("schema", schema.trim());
        }
        Ok(uri.to_string())
    }

    pub(super) fn odbc_fields(&self, edit: bool, cx: &Context<Self>) -> Div {
        let owner = cx.entity();
        let choices = self.odbc_sources.clone();
        let active = value(&self.fields.connection_database, cx);
        let n = choices.len();
        let picker = Button::new("select-odbc-source")
            .small()
            .h(px(32.))
            .label(if n == 0 {
                tr("暂无 DSN").into()
            } else {
                tf!("选择 · {n}", "Select · {n}")
            })
            .dropdown_caret(true)
            .disabled(n == 0)
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu.min_w(px(206.)).max_h(px(274.)).scrollable(true);
                for (name, driver) in &choices {
                    let dsn = name.clone();
                    menu = menu.item(
                        item(
                            &owner,
                            format!("{name}  ·  {driver}"),
                            I::Plug,
                            move |s, w, cx| {
                                let field = s.fields.connection_database.clone();
                                field.update(cx, |f, cx| f.set_value(dsn.clone(), w, cx));
                                s.overlay_feedback = None;
                                cx.notify();
                            },
                        )
                        .checked(name == &active),
                    );
                }
                menu
            });
        column()
            .gap_3()
            .child(
                row()
                    .items_end()
                    .gap_2()
                    .child(field(
                        tr("数据源名称（DSN）"),
                        &self.fields.connection_database,
                    ))
                    .child(div().w(px(151.)).child(field(
                        tr("默认 Schema（可选）"),
                        &self.fields.connection_host,
                    )))
                    .child(picker)
                    .child(
                        icon_btn("reload-odbc-source", I::RefreshCw, tr("刷新系统数据源"))
                            .on_click(cx.listener(|s, _, _, cx| s.list_odbc_sources(cx))),
                    ),
            )
            .child(
                row()
                    .gap_3()
                    .child(field(tr("用户名"), &self.fields.connection_user))
                    .child(field(
                        if self.prompt_password {
                            tr("密码（仅本次）")
                        } else if edit {
                            tr("密码（同一 DSN 和用户可留空）")
                        } else {
                            tr("密码")
                        },
                        &self.fields.connection_password,
                    )),
            )
            .child(div().text_size(px(12.)).text_color(muted()).child(tr(
                "主机、驱动和 TLS 在系统数据源中配置。更改 DSN 或用户名后请重新输入密码。",
            )))
    }
}
