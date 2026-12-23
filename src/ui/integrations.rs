//! Local plugins and opt-in SQL assistance.
use std::{path::PathBuf, time::Duration};

use gpui_shell::plugin::PluginManager;
use tokio::{fs, time::timeout};

use super::*;
use crate::i18n::{tf, tr};

impl Workspace {
    pub(super) fn refresh_plugin_catalog(&mut self, cx: &mut Context<Self>) {
        if self.plugin_refreshing {
            return;
        }
        let Some(project_dirs) = directories::ProjectDirs::from("dev", "Tabula", "Tabula") else {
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
                let host = crate::plugin_api::host_module(
                    self.plugin_formatters.clone(),
                    self.plugin_rows.clone(),
                );
                let manager = PluginManager::new(vec![plugin_dir])
                    .with_host_module(host)
                    .map_err(|error| {
                        anyhow::anyhow!(tf!(
                            "无法注册插件接口 · {error}",
                            "Cannot register the plugin interface · {error}"
                        ))
                    })?;
                self.plugin_manager.insert(manager)
            }
        };
        let diagnostics = manager
            .discover()
            .into_iter()
            .filter_map(Result::err)
            .map(|error| error.to_string())
            .collect::<Vec<_>>();
        self.plugin_catalog = manager
            .available()
            .map(|manifest| PluginCatalogItem {
                id: manifest.id().to_owned(),
                name: manifest.name().to_owned(),
                version: manifest.version().to_owned(),
                manifest: format!("{manifest:#?}"),
                error: None,
            })
            .collect();
        self.plugin_catalog
            .extend(diagnostics.into_iter().map(|error| PluginCatalogItem {
                id: String::new(),
                name: tr("插件清单格式错误").into(),
                version: String::new(),
                manifest: String::new(),
                error: Some(error),
            }));
        Ok(())
    }

    pub(super) fn load_plugin_panel(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.opened_plugins.contains(id) {
            *self.notice.lock() = tf!("插件 {id} 已打开", "Plugin {id} is open");
            cx.notify();
            return;
        }
        if self.plugin_runtime.is_none() {
            let runtime = gpui_shell::components::components()
                .map_err(anyhow::Error::from)
                .and_then(|components| {
                    gpui_shell::ShellRuntime::new_with_components(&mut *cx, components)
                });
            match runtime {
                Ok(runtime) => self.plugin_runtime = Some(runtime),
                Err(error) => {
                    self.plugin_manager_error = Some(tf!(
                        "无法启动插件运行环境 · {error}",
                        "Cannot start the plugin runtime · {error}"
                    ));
                    cx.notify();
                    return;
                }
            }
        }
        let Some(runtime) = self.plugin_runtime.clone() else {
            return;
        };
        self.refresh_plugin_rows();
        let Some(manager) = self.plugin_manager.as_mut() else {
            self.plugin_manager_error = Some(tr("加载插件前请刷新插件列表").into());
            cx.notify();
            return;
        };
        if let Err(error) = manager.load(&runtime, id, |_| true, window, &mut *cx) {
            self.plugin_manager_error = Some(tf!(
                "插件 {id} 加载失败 · {error}",
                "Could not load plugin {id} · {error}"
            ));
            cx.notify();
            return;
        }
        let Some(view) = manager.plugin(id).map(|plugin| plugin.view().clone()) else {
            return;
        };
        let panel_name = gpui_shell::dock::panel_name("tabula", id);
        let panel = cx.new(|cx| {
            gpui_shell::dock::ScriptPanel::new(panel_name, view, cx).with_closable(false)
        });
        if let Some(area) = self.dock_area.clone() {
            area.update(cx, |area, cx| {
                area.add_panel(panel, DockPlacement::Right, None, window, cx);
            });
            self.opened_plugins.insert(id.to_owned());
            self.plugin_manager_error = None;
            *self.notice.lock() = tf!(
                "插件 {id} 已在右侧面板打开",
                "Plugin {id} is already open in the right panel"
            );
        } else {
            self.plugin_manager_error = Some(tr("工作区还在加载").into());
        }
        cx.notify();
    }

    pub(super) fn refresh_plugin_rows(&mut self) {
        let results = self.results.lock();
        let selected = results.get(self.selected_result);
        let cache_key = selected.map(|result| PluginRowsCacheKey {
            result_sets: Arc::as_ptr(&self.results) as usize,
            selected_result: self.selected_result,
            columns: result.columns.as_ptr() as usize,
            column_count: result.columns.len(),
            rows: result.rows.as_ptr() as usize,
            row_count: result.rows.len().min(1_000),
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
    }

    pub(super) fn invalidate_plugin_rows(&mut self) {
        invalidate_plugin_rows_cache(&mut self.plugin_rows_cache_key, &self.plugin_rows);
    }

    pub(super) fn save_ai_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let endpoint = self
            .fields
            .ai_endpoint
            .read(cx)
            .value()
            .to_string()
            .trim()
            .to_owned();
        let model = self
            .fields
            .ai_model
            .read(cx)
            .value()
            .to_string()
            .trim()
            .to_owned();
        let api_key = zeroize::Zeroizing::new(self.fields.ai_api_key.read(cx).value().to_string());
        if let Err(error) = crate::ai::validate_endpoint(&endpoint) {
            *self.notice.lock() = tf!(
                "AI 服务地址无效 · {error}",
                "Invalid AI service address · {error}"
            );
            cx.notify();
            return;
        }
        if model.is_empty() {
            *self.notice.lock() = tr("请填写服务商支持的模型名称").into();
            cx.notify();
            return;
        }
        {
            let input = &self.fields.ai_api_key;
            input.update(cx, |input, cx| input.set_value(String::new(), window, cx));
        }
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || {
                    let _credential_guard = crate::config::keyring::credential_write_lock();
                    let account = crate::ai::account_for(&endpoint)?;
                    let change = !api_key.trim().is_empty();
                    let keyless = !change && crate::ai::is_local(&endpoint);
                    if !change
                        && !keyless
                        && crate::config::keyring::get_ai_api_key(&account)?.is_none()
                    {
                        anyhow::bail!(tr("此地址没有单独保存的密钥，请填写 API 密钥"));
                    }
                    let previous_key = if change {
                        crate::config::keyring::get_ai_api_key(&account)?
                    } else {
                        None
                    };
                    if change {
                        crate::config::keyring::set_ai_api_key(&account, &api_key)?;
                    }
                    if let Err(error) = crate::config::settings::set_ai_config(
                        endpoint,
                        model,
                        account.clone(),
                        keyless,
                    ) {
                        if change {
                            if let Some(previous) = previous_key {
                                crate::config::keyring::set_ai_api_key(&account, &previous)?;
                            } else {
                                crate::config::keyring::delete_ai_api_key(&account)?;
                            }
                        }
                        return Err(error);
                    }
                    Ok(crate::config::settings::load())
                })
                .await;
            let message = match &result {
                Ok(saved) if saved.ai_keyless => tr("已保存本机服务设置，不发送密钥").to_owned(),
                Ok(_) => tr("已保存 AI 设置，密钥按服务地址分别管理").to_owned(),
                Err(e) => tf!(
                    "保存 AI 设置失败 · {e:#}",
                    "Could not save the AI settings · {e:#}"
                ),
            };
            *notice.lock() = message.clone();
            let _ = this.update(cx, |s, cx| {
                if let Ok(saved) = result {
                    s.settings_snapshot.ai_model = saved.ai_model;
                    s.settings_snapshot.ai_endpoint = saved.ai_endpoint;
                    s.settings_snapshot.ai_keyless = saved.ai_keyless;
                    s.settings_snapshot.ai_credential_account = saved.ai_credential_account;
                }
                if s.workspace_tools_open {
                    s.overlay_feedback = Some(message);
                }
                cx.notify();
            });
        })
        .detach();
        *self.notice.lock() = tr("正在保存 AI 设置…").into();
    }
}
