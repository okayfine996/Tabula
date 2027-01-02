//! Single-line workspace inputs live for the entire window. All subscribers
//! and commands refer to the same entities, even before the first render.
use std::path::Path;

use super::*;
use crate::{
    config::settings::AppSettings,
    i18n::{by_locale, tr},
};

const SETTINGS_SEARCH_BYTES: usize = 256;

#[derive(Debug)]
pub(super) struct Fields {
    pub(super) uri: Entity<InputState>,
    pub(super) connection_environment: Entity<InputState>,
    pub(super) connection_name: Entity<InputState>,
    pub(super) connection_host: Entity<InputState>,
    pub(super) connection_port: Entity<InputState>,
    pub(super) connection_user: Entity<InputState>,
    pub(super) connection_password: Entity<InputState>,
    pub(super) connection_schema: Entity<InputState>,
    pub(super) connection_database: Entity<InputState>,
    pub(super) connection_path: Entity<InputState>,
    pub(super) connection_ssl_ca: Entity<InputState>,
    pub(super) connection_ssl_cert: Entity<InputState>,
    pub(super) connection_ssl_key: Entity<InputState>,
    pub(super) folder: Entity<InputState>,
    pub(super) font_family: Entity<InputState>,
    pub(super) connection_sync_passphrase: Entity<InputState>,
    pub(super) connection_sync_folder: Entity<InputState>,
    pub(super) object_filter: Entity<InputState>,
    pub(super) history_filter: Entity<InputState>,
    pub(super) snippet_name: Entity<InputState>,
    pub(super) find: Entity<InputState>,
    pub(super) replace: Entity<InputState>,
    pub(super) filter: Entity<InputState>,
    pub(super) condition_value: Entity<InputState>,
    pub(super) grid_edit: Entity<InputState>,
    pub(super) text_widths: Entity<InputState>,
    pub(super) text_null: Entity<InputState>,
    pub(super) text_skip: Entity<InputState>,
    pub(super) profile_name: Entity<InputState>,
    pub(super) ddl_table: Entity<InputState>,
    pub(super) ddl_column: Entity<InputState>,
    pub(super) ddl_type: Entity<InputState>,
    pub(super) ddl_default: Entity<InputState>,
    pub(super) ddl_index: Entity<InputState>,
    pub(super) palette: Entity<InputState>,
    pub(super) settings_search: Entity<InputState>,
}

impl Fields {
    pub(super) fn new(
        settings: &AppSettings,
        font_family: &str,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let folder = settings
            .connection_sync_path
            .as_deref()
            .and_then(|path| Path::new(path).parent())
            .map(|path| path.to_string_lossy())
            .unwrap_or_default();
        let mut input = |hint: &'static str, initial: &str, masked: bool| {
            cx.new(|cx| {
                let mut state = InputState::new(w, cx).placeholder(hint).masked(masked);
                if !initial.is_empty() {
                    state.set_value(initial.to_owned(), w, cx);
                }
                state
            })
        };
        Self {
            uri: input(tr("粘贴数据库 URI"), "", true),
            connection_environment: input(tr("本地 / 开发 / 预发布 / 生产"), "", false),
            connection_name: input(tr("连接名称"), "", false),
            connection_host: input("localhost", "", false),
            connection_port: input(tr("默认"), "", false),
            connection_user: input(tr("用户名"), "", false),
            connection_password: input("", "", true),
            connection_schema: input(tr("使用搜索路径"), "", false),
            connection_database: input(tr("可选"), "", false),
            connection_path: input(tr("选择文件或输入 :memory:"), "", false),
            connection_ssl_ca: input(tr("PEM 文件路径（可选）"), "", false),
            connection_ssl_cert: input(tr("PEM 文件路径（可选）"), "", false),
            connection_ssl_key: input(tr("PEM 文件路径（可选）"), "", false),
            folder: input("", "", false),
            font_family: input("", font_family, false),
            connection_sync_passphrase: input("", "", true),
            connection_sync_folder: input("", &folder, false),
            object_filter: input(tr("搜索数据库对象"), "", false),
            history_filter: input(tr("搜索 SQL 历史"), "", false),
            snippet_name: input(tr("片段名称"), "", false),
            find: input(tr("查找"), "", false),
            replace: input(tr("替换为"), "", false),
            filter: input(tr("输入条件，按回车筛选"), "", false),
            condition_value: input(tr("值"), "", false),
            grid_edit: input("", "", false),
            text_widths: input(tr("例如 4,8,12,*"), "", false),
            text_null: input(tr("留空保留所有文本"), "", false),
            text_skip: input("0", "", false),
            profile_name: input(tr("预设名称"), "", false),
            ddl_table: input(tr("表名"), "", false),
            ddl_column: input("", "", false),
            ddl_type: input(tr("例如 TEXT"), "", false),
            ddl_default: input(tr("文本需加单引号"), "", false),
            ddl_index: input("", "", false),
            palette: input(tr("搜索命令、连接、表或 SQL 片段"), "", false),
            settings_search: cx.new(|cx| {
                InputState::new(w, cx)
                    .placeholder(by_locale("搜索设置…", "Search settings…"))
                    .validate(|value, _| value.len() <= SETTINGS_SEARCH_BYTES)
            }),
        }
    }
}
