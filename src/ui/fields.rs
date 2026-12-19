//! Single-line workspace inputs live for the entire window. All subscribers
//! and commands refer to the same entities, even before the first render.
use std::path::Path;

use super::*;
use crate::config::settings::AppSettings;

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
    pub(super) ai_endpoint: Entity<InputState>,
    pub(super) ai_model: Entity<InputState>,
    pub(super) ai_api_key: Entity<InputState>,
    pub(super) object_filter: Entity<InputState>,
    pub(super) history_filter: Entity<InputState>,
    pub(super) snippet_name: Entity<InputState>,
    pub(super) find: Entity<InputState>,
    pub(super) replace: Entity<InputState>,
    pub(super) filter: Entity<InputState>,
    pub(super) condition_value: Entity<InputState>,
    pub(super) grid_edit: Entity<InputState>,
    pub(super) ddl_table: Entity<InputState>,
    pub(super) ddl_column: Entity<InputState>,
    pub(super) ddl_type: Entity<InputState>,
    pub(super) ddl_default: Entity<InputState>,
    pub(super) ddl_index: Entity<InputState>,
    pub(super) palette: Entity<InputState>,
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
            uri: input("粘贴数据库 URI", "", true),
            connection_environment: input("Local / Development / Staging / Production", "", false),
            connection_name: input("连接名称", "", false),
            connection_host: input("localhost", "", false),
            connection_port: input("默认", "", false),
            connection_user: input("用户名", "", false),
            connection_password: input("", "", true),
            connection_schema: input("使用搜索路径", "", false),
            connection_database: input("可选", "", false),
            connection_path: input("选择文件或输入 :memory:", "", false),
            connection_ssl_ca: input("", "", false),
            connection_ssl_cert: input("", "", false),
            connection_ssl_key: input("", "", false),
            folder: input("", "", false),
            font_family: input("", font_family, false),
            connection_sync_passphrase: input("", "", true),
            connection_sync_folder: input("", &folder, false),
            ai_endpoint: input("", &settings.ai_endpoint, false),
            ai_model: input("", &settings.ai_model, false),
            ai_api_key: input("", "", true),
            object_filter: input("搜索数据库对象", "", false),
            history_filter: input("搜索 SQL 历史", "", false),
            snippet_name: input("片段名称", "", false),
            find: input("查找", "", false),
            replace: input("替换为", "", false),
            filter: input("输入条件，按回车筛选", "", false),
            condition_value: input("值", "", false),
            grid_edit: input("", "", false),
            ddl_table: input("表名", "", false),
            ddl_column: input("", "", false),
            ddl_type: input("例如 TEXT", "", false),
            ddl_default: input("未指定", "", false),
            ddl_index: input("", "", false),
            palette: input("搜索命令、连接、表或 SQL 片段", "", false),
        }
    }
}
