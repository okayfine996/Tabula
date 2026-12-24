//! Keep SQL feedback local. Schema reads are limited to tables in the
//! connected catalog. Parsing a draft never sends its SQL to a database.
use lsp_types::{Diagnostic, DiagnosticSeverity};

use super::*;
use crate::{
    db::sql_tools::insight,
    engine::mongodb::driver::syntax_warning,
    i18n::{tf, tr},
};

impl Workspace {
    pub(super) fn analyze_editor(&self, cx: &mut Context<Self>) {
        let Some(active) = &self.active else {
            return;
        };
        let kind = active.config.kind.clone();
        let documents = active.driver.mongo_database().is_some();
        if self.perf_scroll_config.is_some()
            || (!documents && !crate::studio::relational(&kind))
            || !self
                .query_tabs
                .get(self.active_tab_index)
                .is_some_and(QueryTab::is_sql)
        {
            return;
        }
        let Some(input) = self.input.clone() else {
            return;
        };
        let state = input.read(cx);
        let value = state.value();
        if value.len() > 64 * 1024 || (!documents && value.is_empty()) {
            return;
        }
        let sql = value.to_string();
        if documents {
            let language = if sql.lines().any(|l| l.trim_start().starts_with("db.")) {
                "javascript"
            } else {
                "json"
            };
            if state.language_name().as_str() != language {
                input.update(cx, |e, cx| e.set_highlighter(language, cx));
            }
        }
        let tables = if !documents && active.driver.ensure_can_reopen().is_ok() {
            self.completion_provider.uncached(&sql)
        } else {
            vec![]
        };
        let runtime = self.runtime.clone();
        let driver = active.driver.clone();
        let namespace = active.config.catalog_namespace().to_string();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || {
                    let diagnostic = if documents {
                        syntax_warning(&sql).map(|(bytes, message)| Diagnostic {
                            range: insight::lsp_range(&sql, bytes),
                            severity: Some(DiagnosticSeverity::WARNING),
                            source: Some("Tabula MongoDB".into()),
                            message,
                            ..Default::default()
                        })
                    } else {
                        insight::warning(&sql, &kind)
                    };
                    Ok((sql, diagnostic))
                })
                .await;
            let Ok((sql, diagnostic)) = result else {
                return;
            };
            let valid = this
                .update(cx, |s, cx| {
                    if s.input.as_ref() != Some(&input)
                        || s.active
                            .as_ref()
                            .is_none_or(|a| !Arc::ptr_eq(&driver, &a.driver))
                        || input.read(cx).value().as_str() != sql
                    {
                        return false;
                    }
                    input.update(cx, |editor, cx| {
                        if let Some(set) = editor.diagnostics_mut() {
                            set.clear();
                            if let Some(diagnostic) = diagnostic {
                                set.push(diagnostic);
                            }
                            cx.notify();
                        }
                    });
                    true
                })
                .unwrap_or(false);
            if !valid || tables.is_empty() {
                return;
            }
            let target = driver.clone();
            let schemas = runtime
                .run(async move {
                    let mut schemas = vec![];
                    for name in tables {
                        if target.ensure_can_reopen().is_err() {
                            break;
                        }
                        if let Ok(schema) = target.describe_table(&namespace, &name).await {
                            schemas.push(schema);
                        }
                    }
                    schemas
                })
                .await;
            if let Ok(schemas) = schemas {
                let _ = this.update(cx, |s, _| {
                    if s.active
                        .as_ref()
                        .is_some_and(|a| Arc::ptr_eq(&driver, &a.driver))
                    {
                        for schema in schemas {
                            s.completion_provider.cache_schema(&schema);
                        }
                    }
                });
            }
        })
        .detach();
    }
    pub(super) fn select_usages(
        &mut self,
        definition: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(editor), Some(active)) = (self.input.clone(), self.active.as_ref()) else {
            return;
        };
        let state = editor.read(cx);
        let Some(info) = insight::symbol(&state.value(), state.cursor(), &active.config.kind)
        else {
            *self.notice.lock() = tr("请将光标放在 SELECT 的表别名或限定字段上").into();
            cx.notify();
            return;
        };
        let ranges = if definition {
            vec![info.definition]
        } else {
            info.occurrences
        };
        let Some(first) = ranges.first() else {
            return;
        };
        editor.update(cx, |input, cx| {
            input.set_selected_range(first.clone(), cx);
            for extra in ranges.iter().skip(1) {
                input.add_selection(extra.clone(), cx);
            }
            w.focus(&input.presentation().focus_handle().clone(), cx);
        });
        *self.notice.lock() = if definition {
            tf!(
                "已定位 {} 的声明",
                "Moved to the declaration of {}",
                info.table
            )
        } else {
            tf!(
                "当前语句中共 {} 处，可同时编辑",
                "{} occurrences in this statement. You can edit them together",
                ranges.len()
            )
        };
        cx.notify();
    }
}
