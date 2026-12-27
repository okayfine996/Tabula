//! Local JavaScript plugins: the list, the access they ask for, and their panels.
use std::{
    fs as files,
    path::{Path, PathBuf},
    time::Duration,
};

use gpui_shell::{
    ScriptView, ShellRuntime,
    components::new_isolated_runtime,
    plugin::{PluginManager, PluginManifest},
};
use serde_json::{Value, json};
use tokio::{fs, time::timeout};

use super::{
    agent::{Asking, is_agent_asking},
    *,
};
use crate::{
    config::dirs::project_dirs,
    i18n::{tf, tr},
    studio::agent::plugin::Access,
};

pub(super) const PLUGIN_PANEL: &str = "tabula_plugin";
const MANIFEST: &str = "gpui-shell.json";

/// The dock tab of a plugin. The script draws the content, and Tabula draws the title.
pub(super) struct PluginPanel {
    title: SharedString,
    /// `None` after the plugin has closed, for example because it could not load again.
    view: Option<Entity<ScriptView>>,
    focus: FocusHandle,
}

/// A plugin that the user has opened. Its panel stays if it loads again.
pub(super) struct OpenPlugin {
    id: String,
    panel: Entity<PluginPanel>,
    /// Each plugin has a manager of its own, because the interface of a manager is the same for
    /// all its plugins, and a plugin must not speak for another one. `None` while it does not run.
    manager: Option<PluginManager>,
}

/// The JavaScript engines, one for each time that a plugin was loaded. In a common one, a script
/// can replace the functions that the others use.
///
/// They stay until the app ends, because a view that outlives its engine aborts the process.
#[derive(Default)]
struct Engines(Vec<Rc<ShellRuntime>>);

impl Global for Engines {}

fn new_engine(cx: &mut App) -> anyhow::Result<Rc<ShellRuntime>> {
    let engine = new_isolated_runtime().map_err(|error| {
        anyhow::anyhow!(tf!(
            "无法启动插件运行环境 · {error}",
            "Cannot start the plugin runtime · {error}"
        ))
    })?;
    cx.default_global::<Engines>().0.push(engine.clone());
    Ok(engine)
}

impl DockBasePanel for PluginPanel {
    fn panel_name(&self) -> &'static str {
        PLUGIN_PANEL
    }
    fn closable(&self, _: &App) -> bool {
        false
    }
}
impl DockPanel for PluginPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some(self.title.clone())
    }
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        row()
            .gap_2()
            .child(glyph(I::Puzzle, 14.).text_color(accent()))
            .child(div().truncate().child(self.title.clone()))
    }
    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}
impl EventEmitter<PanelEvent> for PluginPanel {}
impl Focusable for PluginPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl Render for PluginPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A script can draw outside its panel. It must not cover what the user decides about.
        let note = if is_agent_asking(cx) {
            Some(tr("Agent 正在等待你确认，插件暂时隐藏。"))
        } else {
            self.view
                .is_none()
                .then(|| tr("插件没有在运行。请在“插件”中重新加载。"))
        };
        let page = div().track_focus(&self.focus).size_full();
        match (note, &self.view) {
            (None, Some(view)) => page.child(view.clone()),
            (note, _) => page
                .p_4()
                .children(note.map(|note| super::ai_parts::caption_text("plugin-note", note))),
        }
    }
}

/// The access that a plugin asks for. `None` if the file no longer holds the
/// manifest that was read, so that the list never describes another plugin than the one that runs.
#[expect(
    clippy::disallowed_methods,
    reason = "The plugin manager reads the same small files synchronously just before"
)]
fn requested_access(folder: &Path, manifest: &PluginManifest) -> Option<Access> {
    let nested = files::read_dir(folder).into_iter().flatten().flatten();
    std::iter::once(folder.to_path_buf())
        .chain(nested.map(|entry| entry.path()))
        .filter_map(|root| files::read_to_string(root.join(MANIFEST)).ok())
        .find(|source| PluginManifest::parse(source).is_ok_and(|read| read == *manifest))
        .and_then(|source| serde_json::from_str::<Value>(&source).ok())
        .map(|source| access(&source))
}

fn access(manifest: &Value) -> Access {
    let asked = &manifest["capabilities"];
    let is_set = |value: &Value| match value {
        Value::Array(items) => !items.is_empty(),
        Value::String(text) => !text.is_empty(),
        _ => false,
    };
    // A program can reach the network too.
    let sends = [
        &asked["network"]["hosts"],
        &asked["network"]["http"],
        &asked["fs"]["execute"],
    ];
    Access {
        lines: describe_access(manifest),
        can_send: sends.into_iter().any(is_set),
        asked: json!([asked, manifest["dependencies"]]).to_string(),
    }
}

fn describe_access(manifest: &Value) -> Vec<String> {
    let asked = &manifest["capabilities"];
    let list = |value: &Value| {
        let items = value.as_array().into_iter().flatten();
        items
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut lines = Vec::new();
    let mut add = |names: String, line: fn(&str) -> String| {
        if !names.is_empty() {
            lines.push(line(&names));
        }
    };
    add(list(&asked["fs"]["read"]), |v| {
        tf!("读取文件 · {v}", "Read files · {v}")
    });
    add(list(&asked["fs"]["write"]), |v| {
        tf!("写入文件 · {v}", "Write files · {v}")
    });
    add(list(&asked["fs"]["execute"]), |v| {
        tf!("运行程序 · {v}", "Run programs · {v}")
    });
    add(
        asked["fs"]["execute"].as_str().unwrap_or_default().into(),
        |_| tr("运行任何程序").into(),
    );
    add(list(&asked["network"]["hosts"]), |v| {
        tf!("访问网络 · {v}", "Use the network · {v}")
    });
    for request in asked["network"]["http"].as_array().into_iter().flatten() {
        let host = request["host"].as_str().unwrap_or_default();
        let scheme = request["scheme"].as_str().unwrap_or("https");
        let port = request["port"].as_u64().map(|port| format!(":{port}"));
        let methods = list(&request["methods"]);
        let exact = list(&request["paths"]);
        let prefixes = request["path_prefixes"].as_array().into_iter().flatten();
        let paths = prefixes
            .filter_map(Value::as_str)
            .map(|prefix| format!("{prefix}*"))
            .chain((!exact.is_empty()).then_some(exact))
            .collect::<Vec<_>>()
            .join(", ");
        add(
            format!(
                "{methods} {scheme}://{host}{} {paths}",
                port.unwrap_or_default()
            ),
            |v| tf!("访问网络 · {v}", "Use the network · {v}"),
        );
    }
    let granted = |value: &Value| value.as_bool().unwrap_or_default().then_some("yes");
    add(
        granted(&asked["clipboard"]["read"])
            .unwrap_or_default()
            .into(),
        |_| tr("读取剪贴板").into(),
    );
    add(
        granted(&asked["clipboard"]["write"])
            .unwrap_or_default()
            .into(),
        |_| tr("写入剪贴板").into(),
    );
    add(
        granted(&asked["process"]["exit"])
            .unwrap_or_default()
            .into(),
        |_| tr("退出应用").into(),
    );
    add(list(&asked["process"]["env"]), |v| {
        tf!("读取环境变量 · {v}", "Read environment variables · {v}")
    });
    let packages = manifest["dependencies"].as_object().into_iter().flatten();
    // The short form is only the address.
    let address = |source: &Value| {
        source
            .as_str()
            .or(source["git"].as_str())
            .map(str::to_owned)
    };
    let sources = packages.map(|(name, source)| match address(source) {
        Some(address) => format!("{name} ({address})"),
        None => name.clone(),
    });
    add(sources.collect::<Vec<_>>().join(", "), |v| {
        tf!("使用外部代码 · {v}", "Use outside code · {v}")
    });
    lines
}

impl Workspace {
    pub(super) fn refresh_plugin_catalog(&mut self, cx: &mut Context<Self>) {
        if self.plugin_refreshing {
            return;
        }
        let Some(project_dirs) = project_dirs() else {
            self.plugin_manager_error = Some(tr("无法访问应用数据目录").into());
            return;
        };
        let plugin_dir = project_dirs.data_dir().join("plugins");
        self.plugin_refreshing = true;
        self.plugin_manager_error = None;
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    timeout(Duration::from_secs(10), fs::create_dir_all(&plugin_dir))
                        .await
                        .context(tr("创建插件目录超时"))??;
                    Ok::<_, anyhow::Error>(plugin_dir)
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.plugin_refreshing = false;
                match result.and_then(|dir| s.discover_plugins(dir?)) {
                    Ok(()) => s.plugin_manager_error = None,
                    Err(e) => {
                        s.plugin_manager_error = Some(tf!(
                            "无法读取插件目录 · {e}",
                            "Cannot read the plugin folder · {e}"
                        ))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // The GPUI plugin manager owns the loaded panels on the window thread.
    fn discover_plugins(&mut self, plugin_dir: PathBuf) -> anyhow::Result<()> {
        let manager = match self.plugin_manager.as_mut() {
            Some(manager) => manager,
            None => {
                let manager = PluginManager::new(vec![plugin_dir.clone()]);
                self.plugin_manager.insert(manager)
            }
        };
        let failures = manager
            .discover()
            .into_iter()
            .filter_map(Result::err)
            .map(|error| PluginCatalogItem {
                name: tr("插件清单格式错误").into(),
                manifest_error: Some(error.to_string()),
                ..Default::default()
            })
            .collect::<Vec<_>>();
        self.plugin_catalog = manager
            .available()
            .map(|manifest| {
                let access = requested_access(&plugin_dir, manifest);
                PluginCatalogItem {
                    id: manifest.id().to_owned(),
                    name: manifest.name().to_owned(),
                    version: manifest.version().to_owned(),
                    manifest_error: access
                        .is_none()
                        .then(|| tr("清单在读取时发生了变化，请刷新后再加载").to_owned()),
                    access: access.unwrap_or_default(),
                    load_error: None,
                }
            })
            .chain(failures)
            .collect();
        Ok(())
    }

    pub(super) fn is_plugin_running(&self, id: &str) -> bool {
        let mut open = self.open_plugins.iter();
        open.any(|one| one.id == id && one.manager.is_some())
    }

    /// Opens a plugin, or loads it again if it is open.
    pub(super) fn load_plugin_panel(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(area) = self.dock_area.clone() else {
            self.plugin_manager_error = Some(tr("工作区还在加载").into());
            cx.notify();
            return;
        };
        self.close_plugin(id, cx);
        self.refresh_plugin_rows(cx);
        let started = self.start_plugin(id, window, &mut *cx);
        let failure = started.as_ref().err().map(|error| {
            // A script can have used the interface before it failed.
            self.forget_plugin(id);
            tf!("加载失败 · {error:#}", "Could not load · {error:#}")
        });
        if let Some(item) = self.plugin_catalog.iter_mut().find(|item| item.id == id) {
            item.load_error = failure;
        }
        if let Ok((manager, title, view)) = started {
            self.show_plugin(id, manager, title, view, &area, window, cx);
        }
        self.note_scripts();
        cx.notify();
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "The parts of one plugin that has just loaded"
    )]
    fn show_plugin(
        &mut self,
        id: &str,
        manager: PluginManager,
        title: SharedString,
        view: Entity<ScriptView>,
        area: &Entity<DockArea>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(open) = self.open_plugins.iter_mut().find(|one| one.id == id) {
            open.manager = Some(manager);
            open.panel.update(cx, |panel, cx| {
                panel.title = title.clone();
                panel.view = Some(view);
                cx.notify();
            });
        } else {
            let panel = cx.new(|cx| {
                cx.observe_global::<Asking>(|_, cx| cx.notify()).detach();
                PluginPanel {
                    title: title.clone(),
                    view: Some(view),
                    focus: cx.focus_handle(),
                }
            });
            self.open_plugins.push(OpenPlugin {
                id: id.to_owned(),
                panel: panel.clone(),
                manager: Some(manager),
            });
            area.update(cx, |area, cx| {
                area.add_panel_view(panel_handle(panel), DockPlacement::Right, None, window, cx);
                if !area.is_dock_open(DockPlacement::Right) {
                    area.toggle_dock(DockPlacement::Right, window, cx);
                }
            });
        }
        self.plugin_manager_error = None;
        *self.notice.lock() = tf!(
            "插件 {title} 已在右侧面板打开",
            "Plugin {title} opened in the right panel"
        );
    }

    fn close_plugin(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(open) = self.open_plugins.iter_mut().find(|one| one.id == id) {
            open.panel.update(cx, |panel, cx| {
                panel.view = None;
                cx.notify();
            });
            // This ends its tasks.
            open.manager = None;
        }
        self.forget_plugin(id);
        self.note_scripts();
    }

    /// Takes away what a plugin has registered.
    fn forget_plugin(&mut self, id: &str) {
        self.agent_plugins.remove(id);
        self.plugin_formatters.lock().retain(|one| one.owner != id);
    }

    fn note_scripts(&self) {
        let any = self.open_plugins.iter().any(|one| one.manager.is_some());
        self.agent_plugins.set_scripts(any);
    }

    /// Where the user turns on the tools of an open plugin.
    pub(super) fn agent_tools_hint(&self, id: &str) -> Option<Div> {
        let provider = self.agent_plugins.providers();
        let count = provider.iter().find(|one| one.id == id)?.tools.len();
        Some(div().text_xs().text_color(muted()).child(tf!(
            "Agent 工具：{count} 个。在“AI 助手”设置中启用后，新的对话才能请求使用。",
            "Agent tools: {count}. New conversations can only ask for them after you turn them on \
             in the AI assistant settings."
        )))
    }

    /// Runs a plugin with an interface that only speaks for it. The user has read the access in the
    /// list, so another manifest than the one in the list does not run.
    fn start_plugin(
        &self,
        id: &str,
        window: &mut Window,
        cx: &mut App,
    ) -> anyhow::Result<(PluginManager, SharedString, Entity<ScriptView>)> {
        let missing = || tr("加载插件前请刷新插件列表");
        let catalog = self.plugin_manager.as_ref().context(missing())?;
        let shown = catalog.available().find(|one| one.id() == id);
        let shown = shown.context(missing())?.clone();
        let item = self.plugin_catalog.iter().find(|item| item.id == id);
        let access = item.context(missing())?.access.clone();
        let desk = self
            .agent_plugins
            .desk(id.to_owned(), shown.name().to_owned(), access);
        let host = crate::plugin_api::host_module(
            self.plugin_formatters.clone(),
            self.plugin_rows.clone(),
            desk,
        );
        let mut manager = PluginManager::new(catalog.directories().to_vec())
            .with_host_module(host)
            .map_err(|error| {
                anyhow::anyhow!(tf!(
                    "无法注册插件接口 · {error}",
                    "Cannot register the plugin interface · {error}"
                ))
            })?;
        // Broken manifests of other plugins are in the list already.
        let is_there = manager
            .discover()
            .into_iter()
            .flatten()
            .any(|found| found == shown);
        anyhow::ensure!(is_there, tr("清单在读取时发生了变化，请刷新后再加载"));
        let engine = new_engine(cx)?;
        manager.load(&engine, id, |found| *found == shown, window, cx)?;
        let view = manager.plugin(id).context(missing())?.view().clone();
        Ok((manager, SharedString::from(shown.name().to_owned()), view))
    }

    /// Gives the open plugins the rows of the selected result. A plugin draws from a snapshot, so
    /// its script runs again when they change.
    pub(super) fn refresh_plugin_rows(&mut self, cx: &mut Context<Self>) {
        let results = self.results.lock();
        let selected = results.get(self.selected_result);
        let cache_key = Some(PluginRowsCacheKey {
            result_sets: Arc::as_ptr(&self.results) as usize,
            selected_result: self.selected_result,
            columns: selected.map_or(0, |result| result.columns.as_ptr() as usize),
            column_count: selected.map_or(0, |result| result.columns.len()),
            rows: selected.map_or(0, |result| result.rows.as_ptr() as usize),
            row_count: selected.map_or(0, |result| result.rows.len().min(1_000)),
        });
        if cache_key == self.plugin_rows_cache_key {
            return;
        }
        let visible_rows = selected.map_or_else(Vec::new, |result| {
            crate::plugin_api::result_rows(
                &result.columns,
                &result.rows[..result.rows.len().min(1_000)],
            )
        });
        drop(results);
        *self.plugin_rows.lock() = visible_rows;
        self.plugin_rows_cache_key = cache_key;
        for plugin in self
            .open_plugins
            .iter()
            .filter_map(|one| one.manager.as_ref())
            .flat_map(PluginManager::loaded)
        {
            plugin.view().update(cx, |view, cx| view.refresh(cx));
        }
    }

    pub(super) fn invalidate_plugin_rows(&mut self) {
        invalidate_plugin_rows_cache(&mut self.plugin_rows_cache_key, &self.plugin_rows);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{access, describe_access};
    use crate::i18n::{Locale, set_current};

    #[test]
    fn test_should_tell_whether_a_plugin_can_send() {
        let can_send = |asked: Value| access(&json!({"capabilities": asked})).can_send;
        assert!(!can_send(json!({})));
        assert!(!can_send(
            json!({"fs": {"read": ["a"]}, "network": {"hosts": []}})
        ));
        assert!(can_send(json!({"network": {"hosts": ["one.example"]}})));
        assert!(can_send(
            json!({"network": {"http": [{"host": "one.example"}]}})
        ));
        // A program can send as well.
        assert!(can_send(json!({"fs": {"execute": "*"}})));
        assert!(can_send(json!({"fs": {"execute": ["curl"]}})));
    }

    #[test]
    fn test_should_name_every_access_that_a_plugin_asks_for() {
        set_current(Locale::ZhCn);
        assert!(describe_access(&json!({"capabilities": {}})).is_empty());
        assert!(
            describe_access(&json!({"capabilities": {"clipboard": {"read": false}}})).is_empty()
        );
        let lines = describe_access(&json!({
            "capabilities": {
                "fs": {"read": ["${homeDir}/a", "b"], "write": ["c"], "execute": "*"},
                "network": {
                    "hosts": ["one.example"],
                    "http": [{
                        "host": "two.example", "port": 8443, "methods": ["GET", "POST"],
                        "paths": ["/x"], "path_prefixes": ["/v1/"],
                    }],
                },
                "clipboard": {"read": true, "write": true},
                "process": {"exit": true, "env": ["PATH"]},
            },
            "dependencies": {"kit": {"git": "https://git.example/kit"}, "short": "one/kit"},
        }));
        assert_eq!(
            lines,
            [
                "读取文件 · ${homeDir}/a, b",
                "写入文件 · c",
                "运行任何程序",
                "访问网络 · one.example",
                "访问网络 · GET, POST https://two.example:8443 /v1/*, /x",
                "读取剪贴板",
                "写入剪贴板",
                "退出应用",
                "读取环境变量 · PATH",
                "使用外部代码 · kit (https://git.example/kit), short (one/kit)",
            ]
        );
    }
}
