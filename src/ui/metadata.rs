//! Load or compare table definitions and resolve diagram relationships.
use super::*;

impl Workspace {
    pub(super) fn load_structure(&mut self, cx: &mut Context<Self>) {
        *self.notice.lock() = "正在读取表结构…".into();
        let (Some(active), Some(table)) = (self.active.clone(), self.selected_table.lock().clone())
        else {
            *self.notice.lock() = "请选择要查看结构的表".into();
            return;
        };
        *self.schema_diffs.lock() = None;
        let schema = self.schema.clone();
        let completion_provider = self.completion_provider.clone();
        let notice = self.notice.clone();
        let database = active.config.catalog_namespace().to_owned();
        let driver = active.driver.clone();
        let runtime = self.runtime.clone();
        let request_revision = self
            .structure_request_revision
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let latest_revision = self.structure_request_revision.clone();
        let table_label = table.clone();
        cx.spawn(async move |this, cx| {
            match runtime
                .run(async move { driver.describe_table(&database, &table).await })
                .await
            {
                Ok(Ok(value)) => {
                    if latest_revision.load(Ordering::Relaxed) != request_revision {
                        return;
                    }
                    completion_provider.cache_schema(&value);
                    *schema.lock() = Some(value);
                    *notice.lock() = format!("已读取 {table_label} 的表结构")
                }
                Ok(Err(e)) | Err(e) => {
                    if latest_revision.load(Ordering::Relaxed) != request_revision {
                        return;
                    }
                    *notice.lock() = format!("获取表结构失败 · {e}")
                }
            };
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    pub(super) fn compare_table_across_schemas(&mut self, cx: &mut Context<Self>) {
        let (Some(active), Some(table)) = (self.active.clone(), self.selected_table.lock().clone())
        else {
            *self.notice.lock() = "结构对比前请先选择表".into();
            cx.notify();
            return;
        };
        if self.selected_table_is_view {
            *self.notice.lock() = "视图暂不支持结构对比".into();
            cx.notify();
            return;
        }
        if !matches!(
            active.config.kind,
            DatabaseKind::Postgres | DatabaseKind::Mysql
        ) {
            *self.notice.lock() = "结构对比支持 PostgreSQL Schema 和 MySQL 数据库".into();
            cx.notify();
            return;
        }
        let kind = active.config.kind.clone();
        let source_schema = active.config.catalog_namespace().to_owned();
        let targets = if kind == DatabaseKind::Postgres {
            self.schemas.iter()
        } else {
            self.databases.iter()
        }
        .filter(|schema| schema.as_str() != source_schema)
        .cloned()
        .collect::<Vec<_>>();
        if targets.is_empty() {
            *self.notice.lock() = "当前连接没有其他可比较的数据库或 Schema".into();
            cx.notify();
            return;
        }
        let revision = self
            .schema_diff_revision
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let latest_revision = self.schema_diff_revision.clone();
        let diff_result = self.schema_diffs.clone();
        let notice = self.notice.clone();
        *diff_result.lock() = None;
        let driver = active.driver.clone();
        let runtime = self.runtime.clone();
        let queried_table = table.clone();
        let kind_for_diff = kind.clone();
        let scope_label = if kind == DatabaseKind::Mysql {
            "数据库"
        } else {
            " Schema "
        };
        let completion_scope = scope_label.to_owned();
        cx.spawn(async move |this, cx| {
            let completion_table = queried_table.clone();
            let result = runtime
                .run(async move {
                    let source = driver
                        .describe_table(&source_schema, &queried_table)
                        .await?;
                    let mut diffs = Vec::with_capacity(targets.len());
                    for target_schema in targets {
                        let target_tables = driver.list_tables(&target_schema).await?;
                        let target = if target_tables.iter().any(|name| name == &queried_table) {
                            Some(
                                driver
                                    .describe_table(&target_schema, &queried_table)
                                    .await?,
                            )
                        } else {
                            None
                        };
                        diffs.push(crate::db::schema_diff::compare_table_schemas(
                            &kind_for_diff,
                            &source_schema,
                            &target_schema,
                            &source,
                            target.as_ref(),
                        ));
                    }
                    anyhow::Ok(diffs)
                })
                .await;
            if latest_revision.load(Ordering::Relaxed) != revision {
                return;
            }
            match result {
                Ok(Ok(diffs)) => {
                    let count = diffs.len();
                    *diff_result.lock() = Some(diffs);
                    *notice.lock() =
                        format!("已对比 {count} 个{completion_scope}中的 {completion_table}");
                }
                Ok(Err(error)) | Err(error) => {
                    *diff_result.lock() = None;
                    *notice.lock() = format!("结构对比失败 · {error}");
                }
            }
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        *self.notice.lock() = format!("正在对比不同{scope_label}中的 {table}…");
        cx.notify();
    }

    pub(super) fn generate_er_diagram(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.active.clone() else {
            *self.notice.lock() = "生成关系图前请先连接数据库".into();
            cx.notify();
            return;
        };
        let database = active.config.catalog_namespace().to_owned();
        let revision = self
            .er_diagram_revision
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let latest_revision = self.er_diagram_revision.clone();
        let diagram_state = self.er_diagram.clone();
        let notice = self.notice.clone();
        let driver = active.driver.clone();
        let runtime = self.runtime.clone();
        *diagram_state.lock() = None;
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    let names = driver.list_tables(&database).await?;
                    let mut schemas = Vec::with_capacity(names.len());
                    for name in names {
                        if let Ok(schema) = driver.describe_table(&database, &name).await {
                            schemas.push(schema);
                        }
                    }
                    anyhow::Ok(crate::db::erd::from_table_schemas(schemas, &database))
                })
                .await;
            if latest_revision.load(Ordering::Relaxed) != revision {
                return;
            }
            match result {
                Ok(Ok(diagram)) => {
                    let table_count = diagram.tables.len();
                    let relation_count = diagram.relationships.len();
                    *diagram_state.lock() = Some(diagram);
                    *notice.lock() =
                        format!("关系图 · {table_count} 张表，{relation_count} 条关系");
                }
                Ok(Err(error)) | Err(error) => {
                    *diagram_state.lock() = None;
                    *notice.lock() = format!("生成关系图失败 · {error}");
                }
            }
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        *self.notice.lock() = "正在读取表结构并生成关系图…".into();
        cx.notify();
    }
}
