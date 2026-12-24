//! Connection fields of the engines whose profile keeps extra URI options.
use gpui_kit::component::Selectable as _;

use super::*;
use crate::{
    engine::oracle::driver as oracle,
    i18n::{tf, tr},
};

/// Options that other parts of the form write.
fn shared(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "schema"
            | "search_path"
            | "currentschema"
            | "sslmode"
            | "ssl-mode"
            | "sslrootcert"
            | "ssl-root-cert"
            | "sslca"
            | "ssl-ca"
            | "sslcert"
            | "ssl-cert"
            | "sslkey"
            | "ssl-key"
    )
}

/// Splits a saved query into the options named in `own` and the ones the form
/// does not show. The latter are written back unchanged.
fn split_options<const N: usize>(
    query: Option<&str>,
    own: [&str; N],
) -> ([Option<String>; N], Vec<(String, String)>) {
    let mut found = [const { None }; N];
    let mut rest = Vec::new();
    for (key, value) in url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
        if let Some(slot) = own
            .iter()
            .position(|name| key.eq_ignore_ascii_case(name))
            .and_then(|index| found.get_mut(index))
        {
            if slot.is_none() && !value.trim().is_empty() {
                *slot = Some(value.trim().to_owned());
            }
        } else if !shared(&key) {
            rest.push((key.into_owned(), value.into_owned()));
        }
    }
    (found, rest)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OracleLink {
    Service,
    Sid,
    Ords,
}

#[derive(Clone, Debug)]
pub(in crate::ui) struct OracleForm {
    link: OracleLink,
    role: &'static str,
    /// Older profiles have no `mode`. Adding one to them would count as a
    /// different login and ask for the password again.
    explicit: bool,
    sid: Option<String>,
    source: Option<String>,
    rest: Vec<(String, String)>,
}

const ORACLE_ROLES: [(&str, &str); 3] =
    [("", "默认"), ("sysdba", "SYSDBA"), ("sysoper", "SYSOPER")];

impl OracleForm {
    pub(in crate::ui) fn new(config: Option<&ConnectionConfig>) -> Self {
        let ([mode, sid, role, source], rest) = split_options(
            config.and_then(|c| c.uri_options.as_deref()),
            ["mode", "sid", "role", "dsn"],
        );
        let link = if config.is_some_and(oracle::uses_ords) {
            OracleLink::Ords
        } else if sid.is_some() {
            OracleLink::Sid
        } else {
            OracleLink::Service
        };
        let role = ORACLE_ROLES
            .iter()
            .find(|(value, _)| {
                role.as_deref()
                    .is_some_and(|r| r.eq_ignore_ascii_case(value))
            })
            .map_or("", |(value, _)| value);
        Self {
            link,
            role,
            explicit: mode.is_some() || config.is_none(),
            sid,
            source,
            rest,
        }
    }

    pub(in crate::ui) fn sid(&self) -> Option<&str> {
        self.sid.as_deref()
    }

    pub(super) fn ords(&self) -> bool {
        self.link == OracleLink::Ords
    }

    pub(super) fn database_label(&self) -> &'static str {
        match self.link {
            OracleLink::Service => tr("服务名"),
            OracleLink::Sid => "SID",
            OracleLink::Ords => tr("数据库（可选）"),
        }
    }

    pub(super) fn options(&self, database: &str) -> anyhow::Result<Vec<(String, String)>> {
        let mut pairs = self.rest.clone();
        let mut push = |key: &str, value: &str| pairs.push((key.to_owned(), value.to_owned()));
        if let Some(source) = &self.source {
            push("dsn", source);
            return Ok(pairs);
        }
        if self.ords() {
            push("mode", "ords");
            return Ok(pairs);
        }
        anyhow::ensure!(
            !database.is_empty(),
            tf!(
                "请填写 Oracle {}",
                "Enter the Oracle {}",
                self.database_label()
            )
        );
        if self.explicit {
            push("mode", "native");
        }
        if self.link == OracleLink::Sid {
            push("sid", database);
        }
        if !self.role.is_empty() {
            push("role", self.role);
        }
        Ok(pairs)
    }

    pub(super) fn fields(&self, cx: &Context<Workspace>) -> Div {
        if let Some(source) = &self.source {
            return column().child(div().text_xs().text_color(muted()).child(tf!(
                "通过系统 ODBC 数据源「{source}」连接",
                "Connects through the system ODBC data source \"{source}\""
            )));
        }
        let links = [
            (OracleLink::Service, "service", tr("服务名")),
            (OracleLink::Sid, "sid", "SID"),
            (OracleLink::Ords, "ords", "ORDS (HTTP)"),
        ];
        let mut line = row().flex_wrap().gap_1().child(caption(tr("连接方式")));
        for (link, id, name) in links {
            line = line.child(
                choice(("oracle-link", id), name, self.link == link).on_click(cx.listener(
                    move |s, _, w, cx| {
                        let Some(form) = s.oracle_form.as_mut() else {
                            return;
                        };
                        let was = form.ords();
                        form.link = link;
                        form.explicit = true;
                        if was != form.ords() {
                            let (from, to): (&[&str], &str) = if was {
                                (&["8080", "443", "8443"], "1521")
                            } else {
                                (&["1521", "2484"], "8080")
                            };
                            let port = &s.fields.connection_port;
                            if from.contains(&value(port, cx).trim()) {
                                port.update(cx, |i, cx| i.set_value(to, w, cx));
                            }
                        }
                        s.connection_settings_changed(cx);
                    },
                )),
            );
        }
        let mut form = column().gap_3().child(line);
        if !self.ords() {
            let mut roles = row().gap_1().child(caption(tr("登录角色")));
            for (role, name) in ORACLE_ROLES {
                roles = roles.child(
                    choice(("oracle-role", name), tr(name), self.role == role).on_click(
                        cx.listener(move |s, _, _, cx| {
                            if let Some(form) = s.oracle_form.as_mut() {
                                form.role = role;
                            }
                            s.connection_settings_changed(cx);
                        }),
                    ),
                );
            }
            form = form.child(roles);
        }
        form
    }
}

fn caption(text: &'static str) -> Div {
    div().text_xs().text_color(subtext()).mr_2().child(text)
}

fn choice((group, id): (&'static str, &'static str), name: &'static str, active: bool) -> Button {
    Button::new(SharedString::from(format!("{group}-{id}")))
        .ghost()
        .small()
        .label(name)
        .selected(active)
}

pub(in crate::ui) struct SnowflakeForm {
    warehouse: Entity<InputState>,
    role: Entity<InputState>,
    rest: Vec<(String, String)>,
}

impl SnowflakeForm {
    pub(in crate::ui) fn new(
        query: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let ([warehouse, role], rest) = split_options(query, ["warehouse", "role"]);
        let mut input = |hint: &'static str, value: Option<String>| {
            let input = cx.new(|cx| {
                let mut state = InputState::new(w, cx).placeholder(hint);
                state.set_value(value.unwrap_or_default(), w, cx);
                state
            });
            watch_form_input(&input, cx);
            input
        };
        Self {
            warehouse: input(tr("如 COMPUTE_WH"), warehouse),
            role: input(tr("使用默认角色"), role),
            rest,
        }
    }

    pub(super) fn options(&self, cx: &App) -> Vec<(String, String)> {
        let mut pairs = self.rest.clone();
        for (key, input) in [("warehouse", &self.warehouse), ("role", &self.role)] {
            let value = value(input, cx).trim().to_owned();
            if !value.is_empty() {
                pairs.push((key.to_owned(), value));
            }
        }
        pairs
    }

    pub(super) fn fields(&self) -> Div {
        row()
            .gap_3()
            .child(field(tr("计算仓库"), &self.warehouse))
            .child(field(tr("角色"), &self.role))
    }
}

#[cfg(test)]
mod tests {
    use super::{OracleForm, OracleLink, split_options};
    use crate::{config::connection::ConnectionConfig, engine::oracle::driver as oracle};

    fn rebuilt(form: &OracleForm, database: &str) -> anyhow::Result<ConnectionConfig> {
        let mut url = url::Url::parse("oracle://hr@db.local:1521")?;
        url.set_path(database);
        url.query_pairs_mut().extend_pairs(form.options(database)?);
        ConnectionConfig::from_uri("ora", url.as_ref())
    }

    #[test]
    fn test_should_keep_oracle_profiles_when_the_form_saves_them() -> anyhow::Result<()> {
        for uri in [
            "oracle://hr@db.local:1521/FREEPDB1?mode=native",
            "oracle://hr@db.local:1521/ORCL?mode=native&sid=ORCL&role=sysdba",
            "oracle://hr@db.local:1521/FREEPDB1",
            "oracle://hr@db.local:1521/FREEPDB1?mode=ords",
            "oracle://hr@db.local:1521/x?custom=1&dsn=Finance",
        ] {
            let config = ConnectionConfig::from_uri("ora", uri)?;
            let form = OracleForm::new(Some(&config));
            let saved = rebuilt(&form, config.database.as_deref().unwrap_or_default())?;
            assert_eq!(saved.uri_options, config.uri_options, "{uri}");
            assert!(saved.same_login(&config), "{uri}");
            assert_eq!(oracle::uses_ords(&saved), oracle::uses_ords(&config));
        }
        Ok(())
    }

    #[test]
    fn test_should_name_the_connection_mode_of_new_oracle_profiles() -> anyhow::Result<()> {
        let mut form = OracleForm::new(None);
        assert!(form.options("").is_err());
        assert_eq!(
            rebuilt(&form, "PDB")?.uri_options.as_deref(),
            Some("mode=native")
        );
        form.link = OracleLink::Ords;
        assert!(oracle::uses_ords(&rebuilt(&form, "")?));
        Ok(())
    }

    #[test]
    fn test_should_leave_options_of_other_pages_to_them() {
        let ([warehouse], rest) = split_options(
            Some("Warehouse=W&sslmode=require&schema=A&auth=pat"),
            ["warehouse"],
        );
        assert_eq!(warehouse.as_deref(), Some("W"));
        assert_eq!(rest, [("auth".to_owned(), "pat".to_owned())]);
    }
}
