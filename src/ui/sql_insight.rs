//! Analyze a draft off the UI thread. Only catalog metadata for listed
//! relations can leave the editor. Navigation never executes a query.
use std::{ops::Range, time::Duration};

use gpui_kit::component::input::RopeExt as _;
use lsp_types::{Diagnostic, DiagnosticSeverity, Range as LspRange};
use tokio::{sync::Semaphore, time::timeout};
use tokio_util::task::AbortOnDropHandle;

use super::{sessions::Session, *};
use crate::{
    db::sql_tools::{
        document::{Document, MAX_BYTES},
        insight::{self, Issue},
    },
    engine::mongodb::driver::syntax_warning,
    i18n::{tf, tr},
    sql_completion::{Navigation, Target},
};

// Opening Diagnostics can enqueue every restored editor. Keep parsing off
// the workers needed by the rest of the client, including on cancellation.
static PARSERS: Semaphore = Semaphore::const_new(4);

/// The parser belongs to the draft. A live driver can refine the configured
/// dialect, and is the only source of catalog metadata.
struct DraftSource<'a> {
    config: &'a ConnectionConfig,
    dialect: &'a DatabaseKind,
    live: Option<(&'a Session, &'a Active)>,
}

impl DraftSource<'_> {
    fn accepts(&self, analysis: &Navigation) -> bool {
        analysis.belongs_to(
            self.dialect,
            self.live.map(|(s, _)| &s.completion_provider),
            self.config.catalog_namespace(),
        )
    }
}

struct CatalogLookup {
    driver: Arc<dyn DatabaseDriver>,
    revision: u64,
    provider: Rc<SqlCompletionProvider>,
}

impl CatalogLookup {
    fn current(&self, session: &Session) -> bool {
        session.uses(&self.driver) && session.catalog_revision == self.revision
    }

    async fn describe(
        &self,
        runtime: &AppRuntime,
        namespace: String,
        tables: Vec<String>,
    ) -> anyhow::Result<Vec<TableSchema>> {
        let target = self.driver.clone();
        // Cancelling the editor task must also stop the Tokio loop. A detached
        // loop would keep fetching the remaining tables of an obsolete draft.
        AbortOnDropHandle::new(runtime.spawn(async move {
            let mut schemas = Vec::with_capacity(tables.len());
            for name in tables {
                if target.ensure_can_reopen().is_err() {
                    break;
                }
                match timeout(
                    Duration::from_secs(5),
                    target.describe_table(&namespace, &name),
                )
                .await
                {
                    Ok(Ok(schema)) => schemas.push(schema),
                    Ok(Err(_)) => continue,
                    Err(_) => break,
                }
            }
            schemas
        }))
        .await
        .context("the schema lookup task stopped")
    }
}

impl QueryTab {
    fn clear_analysis(&mut self, cx: &mut Context<Workspace>) {
        self.presentation.analysis_task = None;
        if self.presentation.analysis.take().is_none() {
            return;
        }
        self.state.update(cx, |editor, cx| {
            if let Some(diagnostics) = editor.diagnostics_mut() {
                diagnostics.clear();
            }
            let lsp = editor.lsp_mut();
            lsp.show_document = None;
            lsp.definition_provider = None;
            lsp.hover_provider = None;
            cx.notify();
        });
        cx.notify();
    }

    /// Release the previous catalog even if the next connection takes time
    /// to open or fails. The text and any pending draft save survive.
    pub(super) fn detach_catalog(&mut self, cx: &mut Context<Workspace>) {
        self.clear_analysis(cx);
        self.state.update(cx, |editor, cx| {
            editor.dismiss_lsp_overlays(cx);
            editor.lsp_mut().completion_provider = None;
            cx.notify();
        });
    }
}

impl Workspace {
    fn draft_source(&self, tab: &QueryTab) -> Option<DraftSource<'_>> {
        let id = tab.connection()?;
        if let Some(session) = self.session_for(id) {
            let active = session.active.as_ref()?;
            return Some(DraftSource {
                config: &active.config,
                dialect: active.dialect(),
                live: Some((session, active)),
            });
        }
        let config = self.configs.iter().find(|c| c.id == id)?;
        Some(DraftSource {
            config,
            dialect: &config.kind,
            live: None,
        })
    }

    pub(super) fn editor_dialect(&self, tab: &QueryTab) -> Option<&DatabaseKind> {
        let dialect = self.draft_source(tab)?.dialect;
        (tab.is_sql() && dialect.is_sql()).then_some(dialect)
    }

    pub(super) fn draft_changed(&mut self, editor: EntityId, cx: &mut Context<Self>) {
        let Some(tab) = self
            .query_tabs
            .iter_mut()
            .find(|t| t.state.entity_id() == editor)
        else {
            return;
        };
        tab.clear_analysis(cx);
        if let Some(panel) = &self.raw_log_panel
            && panel.read(cx).buffers.mode == Output::Search
        {
            cx.notify();
        }
        // Persistence snapshots the entire workspace once. Each editor still
        // needs its own analysis even if another tab is edited in the meantime.
        let revision = self
            .draft_revision
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.draft_revision.load(Ordering::Relaxed) == revision {
                    s.persist_query_drafts(cx);
                }
                if let Some(index) = s.tab_index(editor) {
                    s.analyze_tab(index, cx);
                }
            });
        });
        tab.presentation.draft_task = Some(task);
    }

    pub(super) fn analyze_editor(&mut self, cx: &mut Context<Self>) {
        self.analyze_tab(self.active_tab_index, cx);
    }

    /// Restored queries might not have been focused since the connection opened.
    pub(super) fn analyze_missing_editors(&mut self, cx: &mut Context<Self>) {
        for index in 0..self.query_tabs.len() {
            if self.query_tabs.get(index).is_some_and(|tab| {
                tab.is_sql()
                    && tab.presentation.analysis.as_ref().is_none_or(|analysis| {
                        !self
                            .draft_source(tab)
                            .is_some_and(|source| source.accepts(analysis))
                    })
            }) {
                self.analyze_tab(index, cx);
            }
        }
    }

    fn analyze_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.query_tabs.get(index).filter(|tab| tab.is_sql()) else {
            return;
        };
        let Some(source) = self.draft_source(tab) else {
            return;
        };
        let kind = source.dialect.clone();
        let documents = source
            .live
            .is_some_and(|(_, a)| a.driver.mongo_database().is_some());
        if self.perf_scroll_config.is_some() || (!documents && !kind.is_sql()) {
            return;
        }
        let input = tab.state.clone();
        let state = input.read(cx);
        if !(1..=MAX_BYTES).contains(&state.text().len()) {
            if let Some(tab) = self.query_tabs.get_mut(index) {
                tab.clear_analysis(cx);
            }
            return;
        }
        let sql = state.text().to_string();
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
        let runtime = self.runtime.clone();
        let connection = source.config.id.clone();
        let namespace = source.config.catalog_namespace().to_owned();
        let catalog = source.live.map(|(session, active)| CatalogLookup {
            driver: active.driver.clone(),
            revision: session.catalog_revision,
            provider: session.completion_provider.clone(),
        });
        let own = namespace.clone();
        let dialect = kind.clone();
        let editor = input.entity_id();
        let task = cx.spawn(async move |this, cx| {
            let Ok(permit) = PARSERS.acquire().await else {
                return;
            };
            let result = runtime
                .run_blocking(move || {
                    let _permit = permit;
                    if documents {
                        let issues = syntax_warning(&sql)
                            .map(|(bytes, message)| Issue {
                                bytes,
                                message,
                                remove: None,
                            })
                            .into_iter()
                            .collect();
                        Ok(Document {
                            sql,
                            issues,
                            ..Document::default()
                        })
                    } else {
                        Ok(Document::analyze(sql, &kind, &own))
                    }
                })
                .await;
            let Ok(document) = result else { return };
            let analysis = Rc::new(Navigation::new(
                document,
                dialect,
                catalog.as_ref().map(|lookup| &lookup.provider),
                namespace.clone(),
            ));
            let load_metadata = this.update(cx, |s, cx| {
                let Some(index) = s.tab_index(editor) else {
                    return false;
                };
                let Some(source) = s.query_tabs.get(index).and_then(|t| s.draft_source(t)) else {
                    return false;
                };
                if source.config.id != connection
                    || !source.accepts(&analysis)
                    || input.read(cx).text() != analysis.document.sql.as_str()
                {
                    return false;
                }
                s.install_analysis(index, analysis.clone(), documents, cx);
                // Offline drafts and background editors never request metadata.
                index == s.active_tab_index
                    && catalog
                        .as_ref()
                        .is_some_and(|lookup| lookup.current(&s.session))
            });
            let Some(lookup) = catalog else { return };
            if !matches!(load_metadata, Ok(true))
                || documents
                || lookup.driver.ensure_can_reopen().is_err()
            {
                return;
            }
            let tables = analysis.uncached();
            if tables.is_empty() {
                return;
            }
            match lookup.describe(&runtime, namespace, tables).await {
                Ok(schemas) if !schemas.is_empty() => {
                    let _ = this.update(cx, |s, cx| {
                        if s.open_sessions().any(|session| lookup.current(session)) {
                            for schema in &schemas {
                                lookup.provider.cache_schema(schema);
                            }
                            cx.notify();
                        }
                    });
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "Could not inspect the referenced tables"),
            }
        });
        if let Some(tab) = self.query_tabs.get_mut(index) {
            tab.presentation.analysis_task = Some(task);
        }
    }

    fn install_analysis(
        &mut self,
        index: usize,
        analysis: Rc<Navigation>,
        documents: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.query_tabs.get_mut(index) else {
            return;
        };
        tab.presentation.analysis = Some(analysis.clone());
        let owner = cx.weak_entity();
        let id = tab.state.entity_id();
        tab.state.update(cx, |editor, cx| {
            let text = editor.text().clone();
            if let Some(diagnostics) = editor.diagnostics_mut() {
                diagnostics.clear();
                let source = if documents {
                    "Tabula MongoDB"
                } else {
                    "Tabula SQL"
                };
                diagnostics.extend(analysis.document.issues.iter().map(|issue| Diagnostic {
                    range: sql_completion::editor_range(&text, issue.bytes.clone()),
                    severity: Some(DiagnosticSeverity::WARNING),
                    source: Some(source.into()),
                    message: if documents {
                        issue.message.clone()
                    } else {
                        tf!(
                            "本地语法检查 · {}",
                            "Local syntax check · {}",
                            issue.message
                        )
                    },
                    ..Default::default()
                }));
            }
            if !documents {
                let lsp = editor.lsp_mut();
                lsp.definition_provider = Some(analysis.clone());
                lsp.hover_provider = Some(analysis.hover_provider(cx.weak_entity()));
                lsp.show_document = Some(Rc::new(move |params, window, cx| {
                    let catalog = match params.uri.as_str() {
                        Navigation::CATALOG => true,
                        Navigation::LOCAL => false,
                        _ => return false,
                    };
                    let Some(range) = params.selection else {
                        return false;
                    };
                    // The editor owns a mutable borrow while dispatching the
                    // callback. Resolve the link only after that borrow ends.
                    let owner = owner.clone();
                    let analysis = analysis.clone();
                    window.defer(cx, move |w, cx| {
                        let _ = owner.update(cx, |s, cx| {
                            s.follow_link(id, &analysis, range, catalog, w, cx)
                        });
                    });
                    true
                }));
            }
            cx.notify();
        });
        cx.notify();
    }

    fn follow_link(
        &mut self,
        id: EntityId,
        analysis: &Rc<Navigation>,
        range: LspRange,
        catalog: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.query_tabs.get(self.active_tab_index) else {
            return;
        };
        if tab.state.entity_id() != id
            || self.has_overlay()
            || tab
                .presentation
                .analysis
                .as_ref()
                .is_none_or(|a| !Rc::ptr_eq(a, analysis))
            || !self.analysis_is_current(analysis, cx)
        {
            return;
        }
        let text = tab.state.read(cx).text();
        let start = text.position_to_offset(&range.start);
        if catalog {
            if let Some(target) = analysis.target(start) {
                self.open_definition(target, w, cx);
            }
        } else {
            self.jump_to_sql(start..text.position_to_offset(&range.end), w, cx);
        }
    }

    pub(super) fn analysis_is_current(&self, analysis: &Navigation, cx: &App) -> bool {
        let Some(tab) = self.query_tabs.get(self.active_tab_index) else {
            return false;
        };
        self.draft_source(tab).is_some_and(|source| {
            (source.live.is_none() || self.tab_is_on_session()) && source.accepts(analysis)
        }) && self.input.as_ref() == Some(&tab.state)
            && tab.state.read(cx).text() == analysis.document.sql.as_str()
    }

    pub(super) fn jump_to_sql(
        &mut self,
        range: Range<usize>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self.input.clone() else {
            return;
        };
        self.begin_jump(cx);
        input.update(cx, |editor, cx| {
            editor.set_selected_range(range, cx);
            w.focus(editor.presentation().focus_handle(), cx);
        });
        cx.notify();
    }

    pub(super) fn go_to_definition(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self
            .query_tabs
            .get(self.active_tab_index)
            .filter(|t| t.is_sql())
        else {
            return;
        };
        if let Some(analysis) = tab.presentation.analysis.as_ref()
            && self.analysis_is_current(analysis, cx)
            && let Some(target) = analysis.target(tab.state.read(cx).cursor())
        {
            self.open_definition(target, w, cx);
        } else {
            self.select_usages(true, w, cx);
        }
    }

    pub(super) fn open_definition(
        &mut self,
        target: Target,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = self.session.object_views.lock().contains(&target.table);
        self.open_structure_tab(&target.table, view, w, cx);
        let Some(tab) = self.query_tabs.get(self.active_tab_index) else {
            return;
        };
        if tab.structure_context.as_ref().is_some_and(|ctx| {
            ctx.table == target.table
                && self
                    .session
                    .active
                    .as_ref()
                    .is_some_and(|a| ctx.source.matches(&a.config))
        }) {
            let id = tab.state.entity_id();
            self.structure_tab = 0;
            self.inspect_structure_field(id, target.field.as_deref(), w, cx);
        }
    }

    pub(super) fn select_usages(
        &mut self,
        definition: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.query_tabs.get(self.active_tab_index) else {
            return;
        };
        let Some(dialect) = self.editor_dialect(tab) else {
            return;
        };
        let editor = tab.state.clone();
        let state = editor.read(cx);
        let Some(info) = insight::symbol(&state.value(), state.cursor(), dialect) else {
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
        self.begin_jump(cx);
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
