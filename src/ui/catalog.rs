//! Load the database objects of a connection.
use super::*;
use crate::i18n::{tf, tr};

impl Workspace {
    pub(super) fn invalidate_object_cache(&mut self, schema_changed: bool) {
        if schema_changed {
            self.session.completion_provider.clear_schemas();
        }
        // The open table and diagram belong to the selected tab.
        if schema_changed && self.tab_is_on_session() {
            self.er_diagram_revision.fetch_add(1, Ordering::Relaxed);
            *self.er_diagram.lock() = None;
            self.structure_request_revision
                .fetch_add(1, Ordering::Relaxed);
            *self.schema.lock() = None;
            self.schema_diff_revision.fetch_add(1, Ordering::Relaxed);
            *self.schema_diffs.lock() = None;
        }
        let connection = self.session.id();
        for tab in &mut self.query_tabs {
            if tab.connection() != connection {
                continue;
            }
            if schema_changed {
                tab.presentation.schema = None;
                tab.edit_history.clear();
            }
            if let Some(ctx) = &mut tab.grid_context {
                ctx.session.loaded = false;
            }
        }
    }

    fn next_catalog_revision(&mut self) -> u64 {
        self.catalog_revisions += 1;
        self.session.catalog_revision = self.catalog_revisions;
        self.catalog_revisions
    }

    pub(super) fn refresh_objects(&mut self, cx: &mut Context<Self>) {
        self.reload_catalog(true, cx);
    }

    /// A reload replaces one that is still running, whose result may already be out of date.
    pub(super) fn reload_catalog(&mut self, manual: bool, cx: &mut Context<Self>) {
        let Some(active) = self.session.active.clone() else {
            *self.notice.lock() = tr("请先连接数据库").into();
            return;
        };
        let database = active.config.catalog_namespace().to_owned();
        let revision = self.next_catalog_revision();
        let driver = active.driver;
        let target = driver.clone();
        let runtime = self.runtime.clone();
        self.session.object_catalog_loading = true;
        if manual {
            self.load_groups(cx);
            *self.notice.lock() = tr("正在加载数据库对象…").into();
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move { load_object_catalog(driver.as_ref(), &database).await })
                .await;
            let _ = this.update(cx, |workspace, cx| {
                workspace.in_session(&target, |workspace| {
                    if workspace.session.catalog_revision != revision {
                        return;
                    }
                    workspace.session.object_catalog_loading = false;
                    if workspace.notice.lock().as_str() == tr("正在加载数据库对象…") {
                        *workspace.notice.lock() = String::new();
                    }
                    match result {
                        Ok(Ok(ObjectCatalog {
                            tables,
                            views,
                            indexes,
                            functions,
                            databases,
                            schemas,
                        })) => {
                            workspace.session.databases = databases;
                            workspace.session.schemas = schemas;
                            *workspace.session.objects.lock() = tables;
                            *workspace.session.object_views.lock() = views;
                            *workspace.session.object_indexes.lock() = indexes;
                            *workspace.session.object_functions.lock() = functions;
                            workspace.session.tables_loaded = true;
                            workspace.session.indexes_loaded = true;
                            workspace.session.functions_loaded = true;
                        }
                        Ok(Err(error)) | Err(error) => {
                            *workspace.notice.lock() =
                                tf!("加载对象失败 · {error}", "Could not load objects · {error}");
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(super) fn toggle_object_category(
        &mut self,
        category: ObjectCatalogCategory,
        cx: &mut Context<Self>,
    ) {
        if self.session.object_catalog_loading {
            *self.notice.lock() = tr("请等待对象加载完成").into();
            cx.notify();
            return;
        }
        let (expanded, loaded) = match category {
            ObjectCatalogCategory::Tables => (
                &mut self.session.tables_expanded,
                self.session.tables_loaded,
            ),
            ObjectCatalogCategory::Indexes => (
                &mut self.session.indexes_expanded,
                self.session.indexes_loaded,
            ),
            ObjectCatalogCategory::Functions => (
                &mut self.session.functions_expanded,
                self.session.functions_loaded,
            ),
        };
        *expanded = !*expanded;
        let should_load = *expanded && !loaded;
        if should_load {
            self.load_object_category(category, cx);
        } else {
            cx.notify();
        }
    }

    pub(super) fn load_object_category(
        &mut self,
        category: ObjectCatalogCategory,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.session.active.clone() else {
            *self.notice.lock() = tr("请先连接数据库").into();
            cx.notify();
            return;
        };
        if self.session.object_catalog_loading {
            return;
        }
        let database = active.config.catalog_namespace().to_owned();
        let revision = self.next_catalog_revision();
        let driver = active.driver;
        let target = driver.clone();
        let runtime = self.runtime.clone();
        self.session.object_catalog_loading = true;
        *self.notice.lock() = tr("正在加载数据库对象…").into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    match category {
                        ObjectCatalogCategory::Tables => {
                            let mut tables = driver.list_tables(&database).await?;
                            let views = driver.list_views(&database).await?;
                            let view_names = views.iter().cloned().collect();
                            tables.extend(views);
                            tables.sort_unstable();
                            tables.dedup();
                            Ok(LoadedObjectCategory::Tables(tables, view_names))
                        }
                        ObjectCatalogCategory::Indexes => Ok(LoadedObjectCategory::Indexes(
                            driver.list_indexes(&database).await?,
                        )),
                        ObjectCatalogCategory::Functions => Ok(LoadedObjectCategory::Functions(
                            driver.list_functions(&database).await?,
                        )),
                    }
                })
                .await;
            let _ = this.update(cx, |workspace, cx| {
                workspace.in_session(&target, |workspace| {
                    if workspace.session.catalog_revision != revision {
                        return;
                    }
                    workspace.session.object_catalog_loading = false;
                    if workspace.notice.lock().as_str() == tr("正在加载数据库对象…") {
                        *workspace.notice.lock() = String::new();
                    }
                    match result {
                        Ok(Ok(LoadedObjectCategory::Tables(tables, views))) => {
                            *workspace.session.objects.lock() = tables;
                            *workspace.session.object_views.lock() = views;
                            workspace.session.tables_loaded = true;
                        }
                        Ok(Ok(LoadedObjectCategory::Indexes(indexes))) => {
                            *workspace.session.object_indexes.lock() = indexes;
                            workspace.session.indexes_loaded = true;
                        }
                        Ok(Ok(LoadedObjectCategory::Functions(functions))) => {
                            *workspace.session.object_functions.lock() = functions;
                            workspace.session.functions_loaded = true;
                        }
                        Ok(Err(error)) | Err(error) => {
                            *workspace.notice.lock() =
                                tf!("加载对象失败 · {error}", "Could not load objects · {error}");
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(super) fn select_database(&mut self, database: &str, cx: &mut Context<Self>) {
        let Some(active) = &self.session.active else {
            return;
        };
        if database_name(&active.config) == database {
            return;
        }
        if !self
            .session
            .databases
            .iter()
            .any(|candidate| candidate == database)
        {
            *self.notice.lock() = tr("该连接中找不到所选数据库").into();
            cx.notify();
            return;
        }
        self.switch_catalog(Some(database.to_owned()), None, cx);
    }

    pub(super) fn select_schema(&mut self, schema: &str, cx: &mut Context<Self>) {
        let Some(active) = &self.session.active else {
            return;
        };
        if !active.config.kind.info().switches_schema()
            || self.session.active_schema.as_deref() == Some(schema)
        {
            return;
        }
        if !self
            .session
            .schemas
            .iter()
            .any(|candidate| candidate == schema)
        {
            *self.notice.lock() = tr("当前数据库中找不到所选 Schema").into();
            cx.notify();
            return;
        }
        self.switch_catalog(active.config.database.clone(), Some(schema.to_owned()), cx);
    }
}
